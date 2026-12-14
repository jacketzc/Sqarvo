//! 连接授权与 lazy 会话生命周期（#207 实现；V3.1 §3.3/§9）。
//!
//! 契约要点：
//! - 每个档案修订至多一个 `SessionHandle`，首次工具调用才 `SessionManager::connect`；
//!   `list_connections` 只读状态、不触发网络；
//! - 状态机 `not_connected → connected / failed`；失败记录错误分类（不含凭据），
//!   下次调用可重试；断连允许一次「重连 + 重试」；
//! - 进程级 `tokio::sync::Semaphore(≤4, 默认 2)` + `QueryRegistry`
//!   （`QueryLimits.max_concurrent` 同步设置）；同一会话由执行锁天然串行
//!   （ADR 0008），这一点对工具描述如实声明；
//! - 退出清理：`sessions.close_all()` + `queries.remove_session`，仿
//!   backend-service main.rs:130-171/:197 的装配顺序。
//!
//! # 并发三层，互不替代
//!
//! 1. **进程级信号量**：`EffectiveLimits::max_concurrency`（默认 2、硬上限 4）个许可，
//!    由 [`AccessService::acquire_permit`] 发放。许可耗尽时**排队**而不是立即失败：
//!    「同一个数据库连接的查询会串行执行」属于正常语义（V3.1 §9.2），不能让 Agent
//!    误判为系统故障。
//! 2. **`QueryRegistry`**：查询登记、幂等取消与「同时活跃查询数」上限；
//!    `max_concurrent` 与信号量同源，避免两层各算一套。
//! 3. **会话执行锁**：`SessionHandle` 内部那把 `tokio::Mutex`（ADR 0008）保证同一
//!    会话同一时间最多一条在途语句。本模块**不**创建额外会话或连接池去绕开它。
//!
//! # 懒连接为什么需要 per-profile 异步锁
//!
//! 两个并发的首次工具调用若同时看到 `not_connected`，会各自 `connect`，在驱动侧留下
//! 一条无人引用的真实连接。因此建连过程放在 per-profile 的 `tokio::sync::Mutex` 里，
//! 拿到锁后**二次检查**状态。锁的粒度是单个档案修订，不阻塞其他档案；这是
//! AGENTS §11「不跨 await 持锁」的定点例外，理由即此。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use sqarvo_common::{ConnectionId, Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId};
use sqarvo_connection::{SessionHandle, SessionManager};
use sqarvo_driver_api::metadata::MetadataRead;
use sqarvo_driver_api::{IsolationLevel, TransactionOptions};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{
    ConnectionProfile, ProfileDocument, ProfileStore, UnavailableCredentialStore,
    open_default_credential_store,
};
use sqarvo_query_engine::QueryRegistry;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;

use uuid::Uuid;

use crate::config::{EffectiveLimits, MARIADB_MISSING_CREDENTIAL, ValidatedConfig, validate_alias};

pub(crate) const MCP_DRIVER_IDS: [&str; 3] = ["sqlite", "mariadb", "mysql"];
pub(crate) const MCP_SQL_READ_DRIVER_IDS: [&str; 1] = ["postgresql"];

fn metadata_cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The metadata request was canceled",
    )
}

fn sanitize_metadata_error(error: &Error) -> Error {
    match error.code() {
        ErrorCode::PROFILE_REVISION_CONFLICT => return profile_changed(),
        ErrorCode::MCP_QUERY_TIMEOUT => return metadata_timeout(),
        ErrorCode::QUERY_CANCELLED => return metadata_cancelled(),
        _ => {}
    }
    let message = match error.category() {
        ErrorCategory::NotFound => {
            "The database object does not exist or is not visible to the current account"
        }
        ErrorCategory::PermissionDenied => {
            "The current connection does not have permission to read metadata"
        }
        ErrorCategory::InvalidArgument if error.code() == ErrorCode::MCP_INVALID_ARGUMENT => {
            "Check the database and schema arguments or pagination cursor"
        }
        ErrorCategory::Unsupported => {
            "The current driver or object does not support this metadata read"
        }
        ErrorCategory::InvalidArgument => "Invalid metadata target or pagination cursor",
        ErrorCategory::ResourceExhausted => "The metadata read exceeds the server limit",
        _ => "Failed to read database metadata",
    };
    Error::new(error.code(), error.category(), message)
}

fn read_cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The query request was canceled",
    )
}

fn read_timeout() -> Error {
    Error::new(
        ErrorCode::MCP_QUERY_TIMEOUT,
        ErrorCategory::Timeout,
        "The query request timed out",
    )
}

fn check_read_start(token: &CancellationToken, deadline: tokio::time::Instant) -> Result<()> {
    if token.is_cancelled() {
        return Err(read_cancelled());
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(read_timeout());
    }
    Ok(())
}

pub(crate) fn sql_cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The SQL request was canceled",
    )
}

pub(crate) fn sql_timeout() -> Error {
    Error::new(
        ErrorCode::MCP_QUERY_TIMEOUT,
        ErrorCategory::Timeout,
        "The SQL request timed out",
    )
}

fn metadata_timeout() -> Error {
    Error::new(
        ErrorCode::MCP_QUERY_TIMEOUT,
        ErrorCategory::Timeout,
        "The metadata request timed out",
    )
}

/// 连接状态机（V3.1 §3.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionState {
    /// 尚未建立连接（懒连接起点）。
    #[default]
    NotConnected,
    /// 已成功建立连接。
    Connected,
    /// 上次连接失败；下一次调用仍会重试。
    Failed {
        /// 稳定子码（如 `credential.not_found`），不含凭据。
        code: &'static str,
        /// 分类（如 `unavailable`）。
        category: &'static str,
    },
}

impl ConnectionState {
    /// 工具输出与资源里使用的稳定字符串。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NotConnected => "not_connected",
            Self::Connected => "connected",
            Self::Failed { .. } => "failed",
        }
    }

    /// 失败时的子码；其余状态为 `None`。
    #[must_use]
    pub const fn error_code(&self) -> Option<&'static str> {
        match self {
            Self::Failed { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// 失败时的分类；其余状态为 `None`。
    #[must_use]
    pub const fn error_category(&self) -> Option<&'static str> {
        match self {
            Self::Failed { category, .. } => Some(*category),
            _ => None,
        }
    }
}

/// 单个连接的对外状态（`list_connections` / `database://connections` 的数据源）。
///
/// 只含协议允许暴露的连接标识、名称、驱动、数据库及状态。
/// 没有连接串、用户名、凭据引用的影子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionStatusView {
    /// 连接 alias。
    pub alias: String,
    /// Stable identifier from the shared connection profile.
    pub connection_id: Uuid,
    /// Connection name as shown in the desktop client.
    pub display_name: String,
    /// 驱动标识。
    pub driver_id: String,
    /// 档案里的 database 字段（SQLite 为 `None`）。
    pub database: Option<String>,
    /// `not_connected` / `connected` / `failed`。
    pub connection_status: &'static str,
    /// 失败子码（仅在 `failed` 时出现）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<&'static str>,
}

/// 已建立的会话缓存。
///
/// 只记标识，不缓存 `SessionHandle`：句柄是 `Arc` 克隆，缓存它会让「会话已经
/// 被 disconnect」这件事对缓存不可见；每次取句柄都回查 `SessionManager`。
#[derive(Clone)]
struct CachedSession {
    connection_id: ConnectionId,
    session_id: SessionId,
    activity: Arc<AsyncMutex<()>>,
}

// A plan or metadata deadline can drop a connection attempt after the manager
// opened it, but before its read policy was installed and the slot published.
struct UnpublishedSession<'a> {
    guard: &'a AccessGuard,
    cached: Option<CachedSession>,
    setup_permit: Option<Arc<OwnedSemaphorePermit>>,
}

impl Drop for UnpublishedSession<'_> {
    fn drop(&mut self) {
        if let Some(cached) = self.cached.take() {
            if let Some(permit) = self.setup_permit.take() {
                self.guard.retire_unpublished_guarded(&cached, permit);
            } else {
                self.guard.retire_session(cached);
            }
        }
    }
}

struct LeasedSession {
    handle: SessionHandle,
    slot: Arc<Slot>,
    _activity: OwnedMutexGuard<()>,
}

impl LeasedSession {
    fn release_cached(self) -> bool {
        let Self {
            handle,
            slot,
            _activity: activity,
        } = self;
        let state = slot.lock();
        // Revocation detaches the cached session under this same lock. Observe the
        // detach before releasing activity so the request can retain its permit.
        let retired = handle.is_disconnecting()
            || state
                .session
                .as_ref()
                .is_none_or(|cached| cached.session_id != handle.summary().session_id);
        drop(activity);
        drop(state);
        retired
    }
}

/// Own the physical read session and quota through execution and cleanup.
pub(crate) struct SqlSession {
    lease: Option<LeasedSession>,
    guard: Arc<AccessGuard>,
    permit: Arc<OwnedSemaphorePermit>,
    query: Option<QueryId>,
    retire_on_drop: bool,
}

impl SqlSession {
    pub(crate) fn handle(&self) -> &SessionHandle {
        // Only Drop takes the lease, after tool code has finished accessing it.
        &self
            .lease
            .as_ref()
            .expect("active SQL session lease")
            .handle
    }

    pub(crate) fn register(&mut self) -> Result<QueryId> {
        let id = self
            .guard
            .queries
            .register(self.handle().summary().session_id)?;
        self.query = Some(id);
        Ok(id)
    }

    pub(crate) fn settle(&mut self) {
        if let Some(id) = self.query.take() {
            let _ = self.guard.queries.complete(&id);
        }
    }
}

impl Drop for SqlSession {
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        let query = self.query.take();
        if query.is_none() && !self.retire_on_drop {
            return;
        }
        let summary = lease.handle.summary();
        lease.slot.clear_if_current(summary.session_id);
        let permit = Arc::clone(&self.permit);
        let sessions = Arc::clone(&self.guard.sessions);
        let queries = Arc::clone(&self.guard.queries);
        if let Some(id) = query {
            let _ = queries.cancel(&id);
        }
        tokio::spawn(async move {
            let _permit = permit;
            if let Some(id) = query {
                let _ = tokio::time::timeout(SESSION_CLOSE_BUDGET, async {
                    let _ = lease.handle.cancel(&id).await;
                    let _ = lease.handle.close_query(&id).await;
                })
                .await;
            }
            close_unsettled_session(&sessions, summary.connection_id, Some(&lease.handle)).await;
            if let Some(id) = query {
                let _ = queries.complete(&id);
            }
            drop(lease);
        });
    }
}

struct MetadataRegistration {
    read: MetadataRead,
    registry: Arc<QueryRegistry>,
}

impl Drop for MetadataRegistration {
    fn drop(&mut self) {
        self.read.cancel();
        let _ = self.registry.complete(&self.read.id());
    }
}

struct ReadAdmission {
    slot: Arc<Slot>,
    permit: Arc<OwnedSemaphorePermit>,
    _serial: Option<tokio::sync::OwnedMutexGuard<()>>,
}

#[derive(Default)]
struct SlotState {
    state: ConnectionState,
    session: Option<CachedSession>,
}

/// 单个档案修订的懒连接槽位。
struct Slot {
    /// 建连过程的互斥（只在这个档案修订内生效）。
    connect: AsyncMutex<()>,
    sqlserver_operation: Arc<AsyncMutex<()>>,
    revision: u64,
    /// 状态 + 会话缓存。
    state: Mutex<SlotState>,
}

impl Slot {
    fn new(revision: u64) -> Self {
        Self {
            connect: AsyncMutex::new(()),
            sqlserver_operation: Arc::default(),
            revision,
            state: Mutex::new(SlotState::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        // 中毒只可能来自持有者 panic；状态本身仍可用，取回内部值比再 panic 好。
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> ConnectionState {
        self.lock().state
    }

    fn cache(&self) -> Option<CachedSession> {
        self.lock().session.clone()
    }

    fn mark_connected(&self, session: CachedSession) {
        let mut guard = self.lock();
        guard.state = ConnectionState::Connected;
        guard.session = Some(session);
    }

    fn mark_failed(&self, error: &Error) {
        let mut guard = self.lock();
        guard.state = ConnectionState::Failed {
            code: error.code().as_str(),
            category: error.category().as_str(),
        };
        guard.session = None;
    }

    fn clear_if_current(&self, id: SessionId) {
        let mut state = self.lock();
        if state
            .session
            .as_ref()
            .is_some_and(|session| session.session_id == id)
        {
            *state = SlotState::default();
        }
    }
}

/// 操作分类。V1 工具与资源全部使用 `Read`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationType {
    /// 只读操作。
    Read,
    /// 插入新行。
    Insert,
    /// 更新现有行。
    Update,
    /// 删除现有行。
    Delete,
    /// Structured schema change.
    Ddl,
}

// PostgreSQL SQL reads and structured writes have independent admission scopes.
#[derive(Clone, Copy)]
enum DriverScope {
    General,
    ReadSql,
    WriteDml,
    ReadMetadata,
}

/// PostgreSQL metadata tools must choose the server catalog or an exact schema in a database.
#[derive(Clone, Copy)]
pub(crate) enum MetadataScope<'a> {
    Server,
    Database {
        database: &'a str,
        schema: &'a str,
        table: Option<&'a str>,
    },
}

impl<'a> MetadataScope<'a> {
    fn database_for_driver(self, postgres: bool) -> Result<Option<&'a str>> {
        let Self::Database {
            database,
            schema,
            table,
        } = self
        else {
            return Ok(None);
        };
        if postgres {
            if [database, schema]
                .into_iter()
                .chain(table)
                .any(|name| name.is_empty() || name.len() > 1024 || name.contains('\0'))
            {
                return Err(Error::invalid_argument(
                    ErrorCode::MCP_INVALID_ARGUMENT,
                    "PostgreSQL metadata requires an explicit database, schema and valid relation name",
                ));
            }
            Ok(Some(database))
        } else {
            crate::tools::require_non_empty(database, "database")?;
            if let Some(table) = table {
                crate::tools::require_non_empty(table, "table")?;
            }
            Ok(None)
        }
    }
}

/// 一次请求在同一文档修订上作出的授权判定。
pub struct AuthorizedContext {
    document: ProfileDocument,
    /// 通过检查的档案。枚举操作没有指定档案。
    pub profile: Option<ConnectionProfile>,
}

impl AuthorizedContext {
    pub(crate) const fn document(&self) -> &ProfileDocument {
        &self.document
    }

    pub(crate) const fn read_only(&self) -> bool {
        self.document.mcp.read_only
    }
}

/// 每次请求读取共享档案，不持有进程内授权快照。
pub struct AccessGuard {
    config: Arc<ValidatedConfig>,
    store: ProfileStore,
    profile_reads: AsyncMutex<()>,
    slots: Mutex<BTreeMap<Uuid, Arc<Slot>>>,
    closed: AtomicBool,
    sessions: Arc<SessionManager>,
    queries: Arc<QueryRegistry>,
}

impl AccessGuard {
    /// Authorize against the latest shared profile document.
    pub async fn authorize_request(
        &self,
        operation: OperationType,
        alias: Option<String>,
    ) -> Result<AuthorizedContext> {
        self.authorize_with_scope(operation, alias, DriverScope::General)
            .await
    }

    pub(crate) async fn authorize_write_request(
        &self,
        operation: OperationType,
        alias: String,
    ) -> Result<AuthorizedContext> {
        if operation == OperationType::Ddl {
            return Err(access_denied(
                "Structured DML authorization cannot admit DDL",
            ));
        }
        let authorization = self
            .authorize_with_scope(operation, Some(alias), DriverScope::WriteDml)
            .await?;
        if let Some(profile) = &authorization.profile
            && profile.params.driver_id.as_str() == "postgresql"
        {
            self.require_write_profile(profile)?;
        }
        Ok(authorization)
    }

    async fn authorize_with_scope(
        &self,
        operation: OperationType,
        alias: Option<String>,
        scope: DriverScope,
    ) -> Result<AuthorizedContext> {
        let document = self.current_document().await?;
        require_data_access(&document)?;
        let profile = alias
            .as_deref()
            .map(|alias| {
                document.resolve(alias).cloned().map_err(|error| {
                    if error.code() == ErrorCode::PROFILE_NOT_FOUND {
                        Error::not_found(
                            ErrorCode::MCP_CONNECTION_NOT_FOUND,
                            "The connection profile was not found",
                        )
                    } else {
                        error
                    }
                })
            })
            .transpose()?;
        require_operation(&document, operation)?;
        if let Some(profile) = &profile {
            require_mcp_driver(profile, operation, scope)?;
        }
        Ok(AuthorizedContext { document, profile })
    }

    async fn current_document(&self) -> Result<ProfileDocument> {
        let (document, cleanup) = {
            // Keep snapshot reads and slot reconciliation in the same order.
            // The lock is released before any database connection or cleanup.
            let _read = self.profile_reads.lock().await;
            if self.closed.load(Ordering::Relaxed) {
                return Err(access_denied("The MCP service is shutting down"));
            }
            let store = self.store.clone();
            let document = match tokio::task::spawn_blocking(move || store.snapshot()).await {
                Ok(Ok(document)) => Ok(document),
                Ok(Err(error)) => {
                    tracing::warn!(code = %error.code(), "Failed to read the MCP data access policy");
                    Err(access_denied("Failed to read the MCP data access policy"))
                }
                Err(error) => {
                    tracing::warn!(%error, "The MCP data access policy read task failed");
                    Err(access_denied("Failed to read the MCP data access policy"))
                }
            };
            let current = document
                .as_ref()
                .ok()
                .filter(|document| document.mcp.enabled);
            let cleanup = self.sync_slots(current);
            (document, cleanup)
        };
        for task in cleanup {
            let _ = task.await;
        }
        document
    }

    pub(crate) async fn authorize_profile(
        &self,
        operation: OperationType,
        alias: &str,
    ) -> Result<ConnectionProfile> {
        self.authorize_request(operation, Some(alias.to_owned()))
            .await?
            .profile
            .ok_or_else(|| {
                Error::internal("The authorized request is missing a connection profile")
            })
    }

    pub(crate) async fn authorize_sql_profile(&self, alias: &str) -> Result<ConnectionProfile> {
        self.authorize_with_scope(
            OperationType::Read,
            Some(alias.to_owned()),
            DriverScope::ReadSql,
        )
        .await?
        .profile
        .ok_or_else(|| Error::internal("The authorized request is missing a connection profile"))
    }

    #[cfg(test)]
    pub(crate) async fn reauthorize_profile(
        &self,
        operation: OperationType,
        profile: &ConnectionProfile,
    ) -> Result<()> {
        let document = self.current_document().await?;
        require_bound_profile(&document, profile, operation, DriverScope::General)
    }

    async fn reauthorize_write(
        &self,
        operation: OperationType,
        profile: &ConnectionProfile,
    ) -> Result<()> {
        let document = self.current_document().await?;
        require_bound_profile(&document, profile, operation, DriverScope::WriteDml)?;
        self.require_dml_profile(profile, operation)
    }

    async fn reauthorize_read(
        &self,
        profile: &ConnectionProfile,
        scope: DriverScope,
    ) -> Result<()> {
        let document = self.current_document().await?;
        require_bound_profile(&document, profile, OperationType::Read, scope)
    }

    /// Order one-shot DML and commit against shared profile updates. The caller holds
    /// the lock through driver enqueue and releases it before awaiting the reply.
    pub(crate) async fn lock_one_shot_write(
        &self,
        profile: &ConnectionProfile,
        operation: OperationType,
    ) -> Result<impl Send + use<>> {
        if !matches!(
            operation,
            OperationType::Insert | OperationType::Update | OperationType::Delete
        ) {
            return Err(Error::internal(
                "A write session requires a DML operation type",
            ));
        }
        let (document, lock) = self.transaction_snapshot().await.map_err(|error| {
            tracing::warn!(code = %error.code(), "Failed to read the MCP write authorization");
            access_denied("Failed to read the MCP data access policy")
        })?;
        if self.closed.load(Ordering::Relaxed) {
            return Err(access_denied("The MCP service is shutting down"));
        }
        require_bound_profile(&document, profile, operation, DriverScope::WriteDml)?;
        self.require_dml_profile(profile, operation)?;
        if profile.params.driver_id.as_str() == "sqlite"
            && let Some(value) = profile.params.properties.get("read_only")
            && value.trim() != "0"
            && !value.trim().eq_ignore_ascii_case("false")
        {
            return Err(Error::new(
                ErrorCode::from_static("sqlite.read_only"),
                ErrorCategory::PermissionDenied,
                "The SQLite connection is read-only or its write mode is invalid",
            ));
        }
        Ok(lock)
    }

    fn require_write_profile(&self, profile: &ConnectionProfile) -> Result<()> {
        let id = profile.profile_id;
        let revision = profile.revision;
        match profile.params.driver_id.as_str() {
            "mariadb" if !self.config.allows_mariadb_write(id, revision) => {
                Err(Error::unsupported(
                    ErrorCode::CAPABILITY_UNSUPPORTED,
                    "This MariaDB profile is not configured for DBA writes",
                ))
            }
            "mysql" if !self.config.allows_mysql_write(id, revision) => Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "This MySQL profile revision is not configured for DBA writes",
            )),
            "postgresql" if !self.config.allows_postgresql_write(id, revision) => {
                Err(Error::unsupported(
                    ErrorCode::CAPABILITY_UNSUPPORTED,
                    "This PostgreSQL profile revision is not configured for structured writes",
                ))
            }
            _ => Ok(()),
        }
    }

    fn require_dml_profile(
        &self,
        profile: &ConnectionProfile,
        operation: OperationType,
    ) -> Result<()> {
        if operation == OperationType::Insert && profile.params.driver_id.as_str() == "mariadb" {
            return Ok(());
        }
        self.require_write_profile(profile)
    }

    pub(crate) async fn transaction_profile(
        &self,
        alias: String,
    ) -> Result<(ConnectionProfile, u64)> {
        let authorized = self
            .authorize_write_request(OperationType::Insert, alias)
            .await?;
        let profile = authorized
            .profile
            .ok_or_else(|| Error::internal("The write connection profile is missing"))?;
        Ok((profile, authorized.document.revision))
    }

    pub(crate) async fn transaction_snapshot(
        &self,
    ) -> Result<(ProfileDocument, impl Send + use<>)> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.locked_snapshot())
            .await
            .map_err(|_| Error::internal("The MCP policy read task failed"))?
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, BTreeMap<Uuid, Arc<Slot>>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn slot(&self, profile: &ConnectionProfile) -> Option<Arc<Slot>> {
        self.slots()
            .get(&profile.profile_id)
            .filter(|slot| slot.revision == profile.revision)
            .cloned()
    }

    fn sync_slots(&self, document: Option<&ProfileDocument>) -> Vec<tokio::task::JoinHandle<()>> {
        let current: BTreeMap<_, _> = document
            .into_iter()
            .flat_map(|doc| &doc.profiles)
            .map(|profile| (profile.profile_id, profile.revision))
            .collect();
        let mut cleanup = Vec::new();
        let mut slots = self.slots();
        slots.retain(|id, slot| {
            if current.get(id) == Some(&slot.revision) {
                return true;
            }
            cleanup.extend(self.disconnect(slot));
            false
        });
        for (id, revision) in current {
            slots
                .entry(id)
                .or_insert_with(|| Arc::new(Slot::new(revision)));
        }
        cleanup
    }

    fn disconnect(&self, slot: &Slot) -> Option<tokio::task::JoinHandle<()>> {
        let cached = {
            let mut state = slot.lock();
            let cached = state.session.take();
            if cached.is_some() {
                state.state = ConnectionState::NotConnected;
            }
            cached
        };
        self.retire_session(cached?)
    }

    fn retire_session(&self, cached: CachedSession) -> Option<tokio::task::JoinHandle<()>> {
        let activity = Arc::clone(&cached.activity);
        let idle = Arc::clone(&activity).try_lock_owned().ok();
        let was_idle = idle.is_some();
        let sessions = Arc::clone(&self.sessions);
        let queries = Arc::clone(&self.queries);
        // Cleanup continues even if the request observing the change is canceled.
        let task = tokio::spawn(async move {
            let _idle = match idle {
                Some(guard) => guard,
                None => activity.lock_owned().await,
            };
            close_session(&sessions, &queries, &cached).await;
        });
        was_idle.then_some(task)
    }

    fn retire_unpublished_guarded(
        &self,
        cached: &CachedSession,
        permit: Arc<OwnedSemaphorePermit>,
    ) {
        let CachedSession {
            connection_id,
            session_id,
            ..
        } = *cached;
        let sessions = Arc::clone(&self.sessions);
        self.queries.remove_session(&session_id);
        // Setup never published a lease. Keep its quota charged until Disconnect
        // acknowledges closure, including if the original request was dropped.
        tokio::spawn(async move {
            let _permit = permit;
            let handle = sessions.acquire(&session_id).await.ok();
            close_unsettled_session(&sessions, connection_id, handle.as_ref()).await;
        });
    }
}

const SESSION_CLOSE_BUDGET: std::time::Duration = crate::tools::write_transaction::TERMINAL_BUDGET;

async fn close_unsettled_session(
    sessions: &SessionManager,
    connection_id: ConnectionId,
    mut handle: Option<&SessionHandle>,
) {
    loop {
        match tokio::time::timeout(SESSION_CLOSE_BUDGET, sessions.disconnect(&connection_id)).await
        {
            Ok(Ok(_)) => return,
            Ok(Err(error)) if error.code() == ErrorCode::SESSION_NOT_FOUND => return,
            _ => tracing::debug!("MCP session cleanup is unconfirmed"),
        }
        if let Some(session) = handle
            && tokio::time::timeout(SESSION_CLOSE_BUDGET, session.abort_isolated()).await
                == Ok(true)
        {
            handle = None;
        }
        // Keep the quota charged until a retired connection is confirmed closed.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

async fn close_session(sessions: &SessionManager, queries: &QueryRegistry, cached: &CachedSession) {
    queries.remove_session(&cached.session_id);
    if let Err(error) = sessions.disconnect(&cached.connection_id).await {
        tracing::debug!(code = %error.code(), "Failed to disconnect while dropping the MCP session");
    }
}

fn profile_display_name(profile: &ConnectionProfile) -> String {
    if let Some(name) = profile
        .display_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        return name.to_owned();
    }
    // Some desktop profiles use a connection target as their default name.
    // Keep generated usernames, endpoints and full paths out of discovery.
    if profile.name.contains(['@', '/', '\\']) || profile.name == profile.params.host {
        return "Unnamed connection".to_owned();
    }
    profile.name.clone()
}

fn profile_changed() -> Error {
    Error::failed_precondition(
        ErrorCode::PROFILE_REVISION_CONFLICT,
        "The connection profile changed during the request. Retry the operation",
    )
}

fn access_denied(message: &str) -> Error {
    Error::new(
        ErrorCode::MCP_CONNECTION_DENIED,
        ErrorCategory::PermissionDenied,
        message,
    )
}

fn require_data_access(document: &ProfileDocument) -> Result<()> {
    if !document.mcp.enabled {
        return Err(access_denied("Global MCP data access is disabled"));
    }
    Ok(())
}

fn require_operation(document: &ProfileDocument, operation: OperationType) -> Result<()> {
    if document.mcp.read_only && operation != OperationType::Read {
        return Err(access_denied(
            "Sqarvo MCP is in read-only mode. To write to the database, ask the user to turn off Read-only in Sqarvo's MCP settings.",
        ));
    }
    Ok(())
}

fn require_bound_profile(
    document: &ProfileDocument,
    bound: &ConnectionProfile,
    operation: OperationType,
    scope: DriverScope,
) -> Result<()> {
    require_data_access(document)?;
    let current = document
        .profiles
        .iter()
        .find(|profile| profile.profile_id == bound.profile_id);
    // Compare the full binding, including connection parameters and revision.
    if current != Some(bound) {
        return Err(profile_changed());
    }
    require_operation(document, operation)?;
    require_mcp_driver(bound, operation, scope)
}

fn require_mcp_driver(
    profile: &ConnectionProfile,
    operation: OperationType,
    scope: DriverScope,
) -> Result<()> {
    let driver = profile.params.driver_id.as_str();
    if driver == crate::policy::sqlserver::DRIVER_ID {
        return if operation == OperationType::Read {
            Ok(())
        } else {
            Err(crate::policy::sqlserver::unsupported())
        };
    }
    if MCP_DRIVER_IDS.contains(&driver)
        || (matches!(scope, DriverScope::ReadSql) && MCP_SQL_READ_DRIVER_IDS.contains(&driver))
        || (matches!(scope, DriverScope::WriteDml) && driver == "postgresql")
        || (matches!(scope, DriverScope::ReadMetadata) && driver == "postgresql")
    {
        return Ok(());
    }
    Err(Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "MCP has no verified database policy for this driver and operation",
    ))
}

/// 连接授权 + 懒会话 + 并发许可的统一入口。
///
/// #209/#210 只通过这里拿会话：任何工具都不允许自己 `connect`，否则授权与并发
/// 限制都会被绕开。
#[derive(Clone)]
pub struct AccessService {
    config: Arc<ValidatedConfig>,
    sessions: Arc<SessionManager>,
    queries: Arc<QueryRegistry>,
    semaphore: Arc<Semaphore>,
    guard: Arc<AccessGuard>,
    native_lifecycle: Arc<RwLock<()>>,
}

fn write_cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The client canceled the write request",
    )
}

impl AccessService {
    /// 生产装配：内置驱动注册表 + 操作系统凭据存储。
    ///
    /// 凭据存储的打开是同步阻塞的（Linux 走 D-Bus，可能等到解锁），因此放在
    /// `spawn_blocking`；任务自身异常时退回「不可用」实现而不是让服务起不来——
    /// 与 `open_default_credential_store` 永不 panic、永不回退明文的约定一致（ADR 0012）。
    pub async fn assemble(config: Arc<ValidatedConfig>, store: ProfileStore) -> Result<Self> {
        #[cfg(feature = "odbc18")]
        let registry = Arc::new(DriverRegistry::with_odbc18());
        #[cfg(not(feature = "odbc18"))]
        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let credentials = match tokio::task::spawn_blocking(open_default_credential_store).await {
            Ok(store) => store,
            Err(error) => {
                tracing::warn!(%error, "The credential store initialization task failed. Falling back to an unavailable credential store");
                Arc::new(UnavailableCredentialStore)
            }
        };
        let sessions = Arc::new(SessionManager::with_credential_store(registry, credentials));
        tokio::task::spawn_blocking(move || Self::with_session_manager(config, sessions, store))
            .await
            .map_err(|_| Error::internal("The MCP connection profile initialization task failed"))?
    }

    /// 用外部构造的 `SessionManager` 装配（测试注入 `MemoryCredentialStore`）。
    pub fn with_session_manager(
        config: Arc<ValidatedConfig>,
        sessions: Arc<SessionManager>,
        store: ProfileStore,
    ) -> Result<Self> {
        let limits = *config.limits();
        // Startup uses shared profiles after migration removes legacy connections from mcp.json.
        if store.list()?.iter().any(|profile| {
            profile.params.driver_id.as_str() == "mariadb"
                && profile.params.credential_ref.is_none()
        }) {
            tracing::warn!("{MARIADB_MISSING_CREDENTIAL}");
        }
        let queries = Arc::new(QueryRegistry::new(limits.query_limits()));
        let guard = AccessGuard {
            config: Arc::clone(&config),
            store,
            profile_reads: AsyncMutex::new(()),
            slots: Mutex::default(),
            closed: AtomicBool::new(false),
            sessions: Arc::clone(&sessions),
            queries: Arc::clone(&queries),
        };
        Ok(Self {
            config,
            queries,
            semaphore: Arc::new(Semaphore::new(limits.max_concurrency)),
            sessions,
            guard: Arc::new(guard),
            native_lifecycle: Arc::new(RwLock::new(())),
        })
    }

    /// 生效配置。
    #[must_use]
    pub const fn config(&self) -> &Arc<ValidatedConfig> {
        &self.config
    }

    /// 生效限额。
    #[must_use]
    pub fn limits(&self) -> &EffectiveLimits {
        self.config.limits()
    }

    /// 进程级查询登记表（#209 的 SQL 工具必须在这里登记/注销）。
    #[must_use]
    pub const fn queries(&self) -> &Arc<QueryRegistry> {
        &self.queries
    }

    /// 会话管理器（只读访问，供诊断）。
    #[must_use]
    pub const fn session_manager(&self) -> &Arc<SessionManager> {
        &self.sessions
    }

    /// 获取当前有效的授权守卫。
    pub fn guard(&self) -> &AccessGuard {
        &self.guard
    }

    pub(crate) fn shared_guard(&self) -> Arc<AccessGuard> {
        Arc::clone(&self.guard)
    }

    /// 所有已授权连接的状态快照，不建立数据库连接。
    pub async fn statuses(&self) -> Result<Vec<ConnectionStatusView>> {
        let context = self
            .guard
            .authorize_request(OperationType::Read, None)
            .await?;
        let profiles = &context.document.profiles;
        let mut name_counts = BTreeMap::new();
        let mut ids = std::collections::BTreeSet::new();
        for profile in profiles {
            *name_counts.entry(profile.name.as_str()).or_insert(0_usize) += 1;
            ids.insert(profile.profile_id.to_string());
        }
        let mut statuses: Vec<_> = profiles
            .iter()
            .map(|profile| {
                let state = self
                    .guard
                    .slot(profile)
                    .map_or(ConnectionState::NotConnected, |slot| slot.state());
                let id = profile.profile_id.to_string();
                let alias = if validate_alias(&profile.name).is_ok()
                    && name_counts.get(profile.name.as_str()) == Some(&1)
                    && !ids.contains(&profile.name)
                {
                    profile.name.clone()
                } else {
                    id
                };
                ConnectionStatusView {
                    alias,
                    connection_id: profile.profile_id,
                    display_name: profile_display_name(profile),
                    driver_id: profile.params.driver_id.to_string(),
                    database: profile.params.database.clone(),
                    connection_status: state.as_str(),
                    last_error_code: state.error_code(),
                }
            })
            .collect();
        statuses.sort_by(|a, b| a.alias.cmp(&b.alias));
        Ok(statuses)
    }

    #[cfg(test)]
    async fn session(&self, alias: &str) -> Result<SessionHandle> {
        let profile = self
            .guard
            .authorize_profile(OperationType::Read, alias)
            .await?;
        let permit = Arc::new(self.acquire_permit().await?);
        self.lease_session(&profile, &permit, DriverScope::General)
            .await
            .map(|session| session.handle)
    }

    async fn admit_read(&self, profile: &ConnectionProfile) -> Result<ReadAdmission> {
        let slot = self.guard.slot(profile).ok_or_else(profile_changed)?;
        // Wait for the SQL Server profile before taking a process-wide permit. Hold
        // both through result collection and physical cleanup, including a retry.
        let serial = if profile.params.driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID {
            Some(Arc::clone(&slot.sqlserver_operation).lock_owned().await)
        } else {
            None
        };
        let permit = self.acquire_permit().await?;
        Ok(ReadAdmission {
            slot,
            permit: Arc::new(permit),
            _serial: serial,
        })
    }

    async fn lease_session(
        &self,
        profile: &ConnectionProfile,
        permit: &Arc<OwnedSemaphorePermit>,
        scope: DriverScope,
    ) -> Result<LeasedSession> {
        let slot = self.guard.slot(profile).ok_or_else(profile_changed)?;
        self.lease_session_checked(profile, &slot, permit, scope, &|| Ok(()))
            .await
    }

    async fn lease_session_checked(
        &self,
        profile: &ConnectionProfile,
        slot: &Arc<Slot>,
        permit: &Arc<OwnedSemaphorePermit>,
        scope: DriverScope,
        check: &(impl Fn() -> Result<()> + Sync),
    ) -> Result<LeasedSession> {
        let connect_guard = slot.connect.lock().await;
        check()?;
        self.guard.reauthorize_read(profile, scope).await?;
        self.require_current_slot(profile, slot)?;
        let lease = if let Some(lease) = self.cached_handle(slot).await {
            lease
        } else {
            self.guard.reauthorize_read(profile, scope).await?;
            self.require_current_slot(profile, slot)?;
            self.connect_profile(profile, slot, permit, check).await?
        };
        let authorized = self
            .guard
            .reauthorize_read(profile, scope)
            .await
            .and_then(|()| self.require_current_slot(profile, slot))
            .and_then(|()| check());
        if let Err(error) = authorized {
            let summary = lease.handle.summary().clone();
            drop(lease);
            drop(connect_guard);
            if profile.params.driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID {
                self.settle_retired_sqlserver_session(
                    profile,
                    &summary.session_id,
                    &summary.connection_id,
                )
                .await;
            }
            return Err(error);
        }
        Ok(lease)
    }

    fn require_current_slot(&self, profile: &ConnectionProfile, slot: &Arc<Slot>) -> Result<()> {
        self.guard
            .slot(profile)
            .filter(|current| Arc::ptr_eq(current, slot))
            .map(|_| ())
            .ok_or_else(profile_changed)
    }

    async fn connect_profile(
        &self,
        profile: &ConnectionProfile,
        slot: &Arc<Slot>,
        permit: &Arc<OwnedSemaphorePermit>,
        check: &(impl Fn() -> Result<()> + Sync),
    ) -> Result<LeasedSession> {
        check()?;
        let profile_id = profile.profile_id;
        let mut pending = match self.open_read_session(profile, permit, None).await {
            Ok(pending) => pending,
            Err(error) => {
                let error = if profile.params.driver_id.as_str()
                    == crate::policy::sqlserver::DRIVER_ID
                    && error.code() == ErrorCode::DRIVER_NOT_FOUND
                {
                    Error::new(
                        ErrorCode::DRIVER_NOT_FOUND,
                        ErrorCategory::Unavailable,
                        "SQL Server requires an MCP build with ODBC 18 support",
                    )
                } else {
                    error
                };
                slot.mark_failed(&error);
                tracing::warn!(%profile_id, code = %error.code(), category = %error.category(),
                    "Failed to establish the database connection");
                return Err(error);
            }
        };
        let ready = async {
            let cached = pending.cached.as_ref().ok_or_else(profile_changed)?;
            let activity = Arc::clone(&cached.activity).lock_owned().await;
            let handle = self.sessions.acquire(&cached.session_id).await?;
            if handle.is_disconnecting() {
                return Err(profile_changed());
            }
            Ok(LeasedSession {
                handle,
                slot: Arc::clone(slot),
                _activity: activity,
            })
        }
        .await;
        let published = ready.and_then(|lease| {
            check()?;
            // Publish only while this slot belongs to the active registry.
            let slots = self.guard.slots();
            if slots
                .get(&profile_id)
                .is_some_and(|current| Arc::ptr_eq(current, slot))
            {
                let cached = pending.cached.take().ok_or_else(profile_changed)?;
                slot.mark_connected(cached);
                Ok(lease)
            } else {
                Err(profile_changed())
            }
        });
        let lease = match published {
            Ok(lease) => lease,
            Err(error) => {
                // The guarded MySQL/PostgreSQL pending session transfers its permit
                // in Drop. The SQL Server native worker waits for physical closure.
                if profile.params.driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID
                    && let Some(cached) = pending.cached.take()
                {
                    self.queries.remove_session(&cached.session_id);
                    close_unsettled_session(&self.sessions, cached.connection_id, None).await;
                }
                return Err(error);
            }
        };
        tracing::info!(%profile_id, driver = %profile.params.driver_id, "Established a database connection on demand");
        Ok(lease)
    }

    async fn open_read_session(
        &self,
        profile: &ConnectionProfile,
        permit: &Arc<OwnedSemaphorePermit>,
        alternate_database: Option<&str>,
    ) -> Result<UnpublishedSession<'_>> {
        let name = profile.profile_id.to_string();
        let mut params = profile.params.clone();
        let postgres = params.driver_id.as_str() == "postgresql";
        let summary = if postgres {
            if let Some(database) = alternate_database {
                params.database = Some(database.to_owned());
            }
            self.sessions
                .connect_profile(name, profile.clone(), params)
                .await?
        } else {
            self.sessions.connect(name, params).await?
        };
        let mysql = summary.driver_id.as_str() == "mysql";
        let pending = UnpublishedSession {
            guard: &self.guard,
            cached: Some(CachedSession {
                connection_id: summary.connection_id,
                session_id: summary.session_id,
                activity: Arc::new(AsyncMutex::new(())),
            }),
            setup_permit: (mysql || postgres).then(|| Arc::clone(permit)),
        };
        if mysql {
            let handle = self.sessions.acquire(&summary.session_id).await?;
            let setup = crate::tools::mysql::initialize_read_session(&handle);
            tokio::time::timeout(self.limits().query_timeout, setup)
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::MCP_QUERY_TIMEOUT,
                        ErrorCategory::Timeout,
                        "MySQL read session initialization timed out",
                    )
                })??;
        } else if postgres {
            let handle = self.sessions.acquire(&summary.session_id).await?;
            crate::tools::postgresql::initialize_read_session(&handle, self.limits().query_timeout)
                .await?;
        }
        Ok(pending)
    }

    // Alternate databases get their own disposable physical connection. Keeping
    // only the profile's default session cached bounds idle connections.
    async fn lease_postgresql_database(
        &self,
        profile: &ConnectionProfile,
        database: &str,
        permit: &Arc<OwnedSemaphorePermit>,
        scope: DriverScope,
    ) -> Result<LeasedSession> {
        self.guard.reauthorize_read(profile, scope).await?;
        let slot = self.guard.slot(profile).ok_or_else(profile_changed)?;
        let mut pending = self
            .open_read_session(profile, permit, Some(database))
            .await?;
        let cached = pending.cached.as_ref().ok_or_else(profile_changed)?;
        let handle = self.sessions.acquire(&cached.session_id).await?;
        let activity = Arc::clone(&cached.activity).lock_owned().await;
        self.guard.reauthorize_read(profile, scope).await?;
        self.require_current_slot(profile, &slot)?;
        pending.cached.take();
        Ok(LeasedSession {
            handle,
            slot,
            _activity: activity,
        })
    }

    /// 在同一 alias 上执行一次工具操作：全局并发许可 + 懒会话 + **一次**断连重试。
    ///
    /// 「断连」只认明确表示会话已消失的错误（见 `is_stale_session_error`）：
    /// 语法错误、权限拒绝等一律原样返回，不做无意义重试。
    pub async fn run<T, F, Fut>(&self, alias: &str, operation: F) -> Result<T>
    where
        F: Fn(SessionHandle) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let profile = self
            .guard
            .authorize_profile(OperationType::Read, alias)
            .await?;
        self.run_on_profile(&profile, operation).await
    }

    pub(crate) async fn run_on_profile<T, F, Fut>(
        &self,
        profile: &ConnectionProfile,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(SessionHandle) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let admission = self.admit_read(profile).await?;
        let lease = self
            .lease_session(profile, &admission.permit, DriverScope::General)
            .await?;
        let session_id = lease.handle.summary().session_id;
        match Self::run_leased(lease, &operation).await {
            Ok(value) => Ok(value),
            Err(error) if is_stale_session_error(&error) => {
                tracing::warn!(profile_id = %profile.profile_id, code = %error.code(),
                    "The session is no longer valid. Reconnecting and retrying once");
                self.invalidate_session(profile, &session_id).await;
                Self::run_leased(
                    self.lease_session(profile, &admission.permit, DriverScope::General)
                        .await?,
                    &operation,
                )
                .await
            }
            Err(error) => Err(error),
        }
    }

    /// A SQL Server read owns its cache lease and permit until native cleanup settles.
    pub(crate) async fn run_sqlserver_query<T, F, Fut>(
        &self,
        profile: ConnectionProfile,
        deadline: tokio::time::Instant,
        cancel: impl std::future::Future<Output = ()> + Send,
        execute: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Fn(SessionHandle, tokio::time::Instant, CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        tokio::pin!(cancel);
        let admission = tokio::select! {
            biased;
            () = &mut cancel => return Err(read_cancelled()),
            () = tokio::time::sleep_until(deadline) => return Err(read_timeout()),
            result = self.admit_read(&profile) => result?,
        };
        let token = CancellationToken::new();
        let _cancel_on_drop = token.clone().drop_guard();
        let access = self.clone();
        let lifecycle = self.native_read_lifecycle()?;
        let worker = tokio::spawn(async move {
            let admission = admission;
            let _lifecycle = lifecycle;
            let mut retry = true;
            loop {
                let lease = access
                    .lease_session_checked(
                        &profile,
                        &admission.slot,
                        &admission.permit,
                        DriverScope::General,
                        &|| check_read_start(&token, deadline),
                    )
                    .await?;
                let handle = lease.handle.clone();
                let id = handle.summary().session_id;
                let result = execute(handle.clone(), deadline, token.clone()).await;
                let retired = lease.release_cached();
                let stale = result.as_ref().is_err_and(is_stale_session_error);
                if stale || retired {
                    access
                        .settle_retired_sqlserver_session(
                            &profile,
                            &id,
                            &handle.summary().connection_id,
                        )
                        .await;
                }
                if !stale || !retry {
                    return result;
                }
                retry = false;
            }
        });
        tokio::select! {
            biased;
            () = &mut cancel => Err(read_cancelled()),
            () = tokio::time::sleep_until(deadline) => Err(read_timeout()),
            result = worker => result.map_err(|_| Error::internal("The SQL Server read task failed"))?,
        }
    }

    /// Run one authorized operation on a disposable physical session, without replay.
    ///
    /// The spawned owner disconnects the session before releasing the concurrency permit,
    /// even when the protocol handler stops waiting. The operation must observe cancellation
    /// before issuing commit and must retain its actual commit outcome.
    pub async fn run_write<T, F, Fut>(
        &self,
        alias: &str,
        operation: OperationType,
        execute: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.run_write_cancellable(alias, operation, &CancellationToken::new(), execute)
            .await
    }

    pub(crate) fn require_write_profile(&self, profile: &ConnectionProfile) -> Result<()> {
        self.guard.require_write_profile(profile)
    }

    pub(crate) fn sessions(&self) -> &Arc<SessionManager> {
        &self.sessions
    }

    /// Run a plan with cancellation during queueing and one request deadline.
    pub(crate) async fn run_plan<T, F, Fut, C, Cancelled>(
        &self,
        alias: &str,
        database: &str,
        cancel: &C,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(SqlSession, tokio::time::Instant) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
        C: Fn() -> Cancelled + Sync,
        Cancelled: std::future::Future<Output = ()> + Send,
    {
        let deadline = tokio::time::Instant::now() + self.limits().query_timeout;
        let profile = tokio::select! {
            biased;
            () = cancel() => return Err(sql_cancelled()),
            result = tokio::time::timeout_at(deadline, self.guard.authorize_sql_profile(alias)) =>
                result.map_err(|_| sql_timeout())??,
        };
        if profile.params.driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID {
            return Err(crate::policy::sqlserver::unsupported());
        }
        self.run_sql_on_profile(&profile, database, deadline, cancel, operation)
            .await
    }

    pub(crate) async fn run_sql_on_profile<T, F, Fut, C, Cancelled>(
        &self,
        profile: &ConnectionProfile,
        database: &str,
        deadline: tokio::time::Instant,
        cancel: &C,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(SqlSession, tokio::time::Instant) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
        C: Fn() -> Cancelled + Sync,
        Cancelled: std::future::Future<Output = ()> + Send,
    {
        let postgres = profile.params.driver_id.as_str() == "postgresql";
        let alternate = postgres
            && !database.is_empty()
            && profile.params.database.as_deref() != Some(database);
        let execute = || async {
            let session = tokio::select! {
                biased;
                () = cancel() => return Err(sql_cancelled()),
                result = tokio::time::timeout_at(deadline, async {
                    let permit = Arc::new(self.acquire_permit().await?);
                    let lease = if alternate {
                        self.lease_postgresql_database(profile, database, &permit, DriverScope::ReadSql).await?
                    } else {
                        self.lease_session(profile, &permit, DriverScope::ReadSql).await?
                    };
                    let slot = Arc::clone(&lease.slot);
                    let mut session = SqlSession { lease: Some(lease), guard: Arc::clone(&self.guard), permit, query: None, retire_on_drop: alternate };
                    if postgres {
                        // Arm retirement before probing and keep the same lease
                        // through authorization, dispatch, and cursor cleanup.
                        let id = session.register()?;
                        crate::tools::postgresql::verify_read_session(session.handle(), self.limits().query_timeout, id).await?;
                        self.guard.reauthorize_read(profile, DriverScope::ReadSql).await?;
                        self.require_current_slot(profile, &slot)?;
                        session.settle();
                    }
                    Ok::<_, Error>(session)
                }) => result.map_err(|_| sql_timeout())??,
            };
            Ok::<_, Error>(operation(session, deadline).await)
        };
        match execute().await? {
            // A lost physical session is retired by its SQL owner. A retry obtains
            // its own permit while that cleanup retains the original permit.
            Err(error) if is_stale_session_error(&error) => execute().await?,
            result => result,
        }
    }

    /// Run a read-only metadata request under one deadline and query registration.
    pub(crate) async fn run_metadata<T, F, Fut>(
        &self,
        alias: &str,
        cancellation: &CancellationToken,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle, MetadataRead) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        let deadline = tokio::time::Instant::now() + self.limits().query_timeout;
        let profile = self
            .metadata_profile(alias, DriverScope::General, cancellation, deadline)
            .await?;
        self.run_metadata_on_profile(&profile, cancellation, deadline, operation)
            .await
    }

    pub(crate) async fn authorize_metadata(
        &self,
        alias: &str,
        cancellation: &CancellationToken,
    ) -> Result<(ConnectionProfile, tokio::time::Instant)> {
        let deadline = tokio::time::Instant::now() + self.limits().query_timeout;
        let profile = self
            .metadata_profile(alias, DriverScope::ReadMetadata, cancellation, deadline)
            .await?;
        Ok((profile, deadline))
    }

    pub(crate) async fn run_metadata_on_profile<T, F, Fut>(
        &self,
        profile: &ConnectionProfile,
        cancellation: &CancellationToken,
        deadline: tokio::time::Instant,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle, MetadataRead) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        let admission = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(metadata_cancelled()),
            () = tokio::time::sleep_until(deadline) => return Err(metadata_timeout()),
            result = self.admit_read(profile) => result.map_err(|error| sanitize_metadata_error(&error))?,
        };
        let worker_cancellation = cancellation.child_token();
        let _cancel_on_drop = worker_cancellation.clone().drop_guard();
        let access = self.clone();
        let profile = profile.clone();
        let sqlserver = profile.params.driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID;
        let lifecycle = sqlserver
            .then(|| self.native_read_lifecycle())
            .transpose()?;
        let worker = tokio::spawn(async move {
            let admission = admission;
            let _lifecycle = lifecycle;
            let lease = if sqlserver {
                access
                    .lease_session_checked(
                        &profile,
                        &admission.slot,
                        &admission.permit,
                        DriverScope::General,
                        &|| check_read_start(&worker_cancellation, deadline),
                    )
                    .await
            } else {
                tokio::select! {
                    biased;
                    () = worker_cancellation.cancelled() => return Err(metadata_cancelled()),
                    () = tokio::time::sleep_until(deadline) => return Err(metadata_timeout()),
                    result = access.lease_session(&profile, &admission.permit, DriverScope::General) => result,
                }
            }
            .map_err(|error| sanitize_metadata_error(&error))?;
            let track = MetadataRegistration {
                read: MetadataRead::new(
                    access.queries.register(lease.handle.summary().session_id)?,
                ),
                registry: Arc::clone(&access.queries),
            };
            let handle = &lease.handle;
            let future = operation(handle.clone(), track.read.clone());
            tokio::pin!(future);
            let outcome = tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => Err(metadata_timeout()),
                () = worker_cancellation.cancelled() => Err(metadata_cancelled()),
                result = &mut future => Ok(result),
            };
            let (native, interrupted) = match outcome {
                Ok(native) => (native, None),
                Err(error) => {
                    // Keep the driver's operation pinned until it acknowledges completion.
                    track.read.cancel();
                    let _ = track.registry.cancel(&track.read.id());
                    let _ = handle.cancel(&track.read.id()).await;
                    (future.await, Some(error))
                }
            };
            let session = handle.summary().clone();
            let retire = if sqlserver {
                lease.release_cached() || native.as_ref().is_err_and(is_stale_session_error)
            } else {
                drop(lease);
                false
            };
            if retire {
                access
                    .settle_retired_sqlserver_session(
                        &profile,
                        &session.session_id,
                        &session.connection_id,
                    )
                    .await;
            }
            drop(track);
            interrupted.map_or_else(
                || native.map_err(|error| sanitize_metadata_error(&error)),
                Err,
            )
        });
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(metadata_cancelled()),
            () = tokio::time::sleep_until(deadline) => Err(metadata_timeout()),
            result = worker => result.map_err(|_| Error::internal("The metadata request task failed"))?,
        }
    }

    pub(crate) async fn run_metadata_tool<T, F, Fut>(
        &self,
        alias: &str,
        target: MetadataScope<'_>,
        consistent_snapshot: bool,
        cancellation: &CancellationToken,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle, MetadataRead) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.run_metadata_request(
            alias,
            Some(target),
            consistent_snapshot,
            cancellation,
            operation,
        )
        .await
    }

    pub(crate) async fn run_metadata_listing<T, F, Fut>(
        &self,
        profile: &ConnectionProfile,
        target: MetadataScope<'_>,
        cancellation: &CancellationToken,
        deadline: tokio::time::Instant,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Fn(SessionHandle) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        if profile.params.driver_id.as_str() == "postgresql" {
            self.run_authorized_metadata(
                profile.clone(),
                Some(target),
                false,
                cancellation,
                deadline,
                move |handle, _| operation(handle),
            )
            .await
        } else {
            target.database_for_driver(false)?;
            self.run_on_profile(profile, operation).await
        }
    }

    async fn metadata_profile(
        &self,
        alias: &str,
        scope: DriverScope,
        cancellation: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<ConnectionProfile> {
        let context = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(metadata_cancelled()),
            result = tokio::time::timeout_at(deadline, self.guard.authorize_with_scope(OperationType::Read, Some(alias.to_owned()), scope)) =>
                result.map_err(|_| metadata_timeout())?.map_err(|error| sanitize_metadata_error(&error))?,
        };
        context.profile.ok_or_else(|| {
            Error::internal("The authorized request is missing a connection profile")
        })
    }

    async fn run_metadata_request<T, F, Fut>(
        &self,
        alias: &str,
        target: Option<MetadataScope<'_>>,
        consistent_snapshot: bool,
        cancellation: &CancellationToken,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle, MetadataRead) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        let deadline = tokio::time::Instant::now() + self.limits().query_timeout;
        let scope = if target.is_some() {
            DriverScope::ReadMetadata
        } else {
            DriverScope::General
        };
        let profile = self
            .metadata_profile(alias, scope, cancellation, deadline)
            .await?;
        self.run_authorized_metadata(
            profile,
            target,
            consistent_snapshot,
            cancellation,
            deadline,
            operation,
        )
        .await
    }

    async fn run_authorized_metadata<T, F, Fut>(
        &self,
        profile: ConnectionProfile,
        target: Option<MetadataScope<'_>>,
        consistent_snapshot: bool,
        cancellation: &CancellationToken,
        deadline: tokio::time::Instant,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle, MetadataRead) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        if profile.params.driver_id.as_str() != "postgresql" {
            if let Some(target) = target {
                target.database_for_driver(false)?;
            }
            return self
                .run_metadata_on_profile(&profile, cancellation, deadline, operation)
                .await;
        }
        let scope = DriverScope::ReadMetadata;
        let database = target
            .ok_or_else(|| Error::internal("Missing PostgreSQL metadata scope"))?
            .database_for_driver(true)?;
        let mut session = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(metadata_cancelled()),
            result = tokio::time::timeout_at(deadline, async {
                let alternate = database.filter(|database| profile.params.database.as_deref() != Some(*database));
                let permit = Arc::new(self.acquire_permit().await?);
                let lease = if let Some(database) = alternate {
                    self.lease_postgresql_database(&profile, database, &permit, scope).await?
                } else {
                    self.lease_session(&profile, &permit, scope).await?
                };
                Ok::<_, Error>(SqlSession { lease: Some(lease), guard: Arc::clone(&self.guard), permit, query: None, retire_on_drop: alternate.is_some() })
            }) => result.map_err(|_| metadata_timeout())?.map_err(|error| sanitize_metadata_error(&error))?,
        };
        let read = MetadataRead::new(session.register()?);
        let timeout = self.limits().query_timeout;
        let worker_cancellation = cancellation.child_token();
        let _cancel_on_drop = worker_cancellation.clone().drop_guard();
        let worker = tokio::spawn(async move {
            let handle = session.handle().clone();
            let guard = Arc::clone(&session.guard);
            let future = async {
                crate::tools::postgresql::verify_read_session(&handle, timeout, read.id()).await?;
                guard.reauthorize_read(&profile, scope).await?;
                // Catalog discovery and each dependent read must resolve names in
                // one snapshot. Rechecking names after the read misses an A-B-A swap.
                let snapshot = if consistent_snapshot {
                    Some(
                        handle
                            .begin_transaction(TransactionOptions {
                                isolation: IsolationLevel::RepeatableRead,
                                read_only: true,
                            })
                            .await?,
                    )
                } else {
                    None
                };
                let result = operation(handle.clone(), read.clone()).await;
                if let Some(snapshot) = snapshot {
                    // A confirmed rollback is required before releasing the lease.
                    // An unconfirmed cleanup error leaves the query armed for retirement.
                    handle
                        .rollback_transaction(&snapshot.transaction_id)
                        .await?;
                }
                Ok::<_, Error>(result)
            };
            let mut future = std::pin::pin!(future);
            let error = tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => metadata_timeout(),
                () = worker_cancellation.cancelled() => metadata_cancelled(),
                result = &mut future => {
                    let result = result.map_err(|error| sanitize_metadata_error(&error))?;
                    if !result.as_ref().is_err_and(is_stale_session_error) {
                        session.settle();
                    }
                    return result.map_err(|error| sanitize_metadata_error(&error));
                }
            };
            read.cancel();
            // PostgreSQL catalog calls retire their socket if dropped in flight.
            // The lease owner retains the permit and registration through cleanup.
            Err(error)
        });
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(metadata_cancelled()),
            () = tokio::time::sleep_until(deadline) => Err(metadata_timeout()),
            result = worker => result.map_err(|_| Error::internal("The metadata request task failed"))?,
        }
    }

    /// Run a write or preview with cancellable, time-bounded connection initialization.
    pub async fn run_write_cancellable<T, F, Fut>(
        &self,
        alias: &str,
        operation: OperationType,
        cancelled: &CancellationToken,
        execute: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        let profile = self.guard.authorize_profile(operation, alias).await?;
        self.run_write_on_profile(profile, None, operation, cancelled, execute)
            .await
    }

    pub(crate) async fn run_write_on_profile<T, F, Fut>(
        &self,
        profile: ConnectionProfile,
        database: Option<String>,
        operation: OperationType,
        cancelled: &CancellationToken,
        execute: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(SessionHandle) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        if matches!(operation, OperationType::Read | OperationType::Ddl) {
            return Err(Error::internal(
                "A write session requires a DML operation type",
            ));
        }
        self.guard.reauthorize_write(operation, &profile).await?;
        let mut params = profile.params.clone();
        match (params.driver_id.as_str(), database) {
            ("postgresql", Some(database)) => params.database = Some(database),
            ("postgresql", None) => {
                return Err(Error::invalid_argument(
                    ErrorCode::MCP_INVALID_ARGUMENT,
                    "PostgreSQL structured writes require an explicit database",
                ));
            }
            (_, None) => {}
            (_, Some(_)) => {
                return Err(Error::internal(
                    "Only PostgreSQL structured writes set the physical database",
                ));
            }
        }
        let (lifecycle, permit) = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(write_cancelled()),
            permits = async {
                let lifecycle = self.native_lifecycle.clone().read_owned().await;
                Ok::<_, Error>((lifecycle, self.acquire_permit().await?))
            } => permits?,
        };
        let cancelled = cancelled.clone();
        let timeout = self.limits().query_timeout;
        let guard = Arc::clone(&self.guard);
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            guard.reauthorize_write(operation, &profile).await?;
            let summary = tokio::select! {
                biased;
                () = cancelled.cancelled() => return Err(write_cancelled()),
                result = tokio::time::timeout(timeout, sessions.connect(profile.profile_id.to_string(), params)) => {
                    result.map_err(|_| Error::new(
                        ErrorCode::MCP_QUERY_TIMEOUT,
                        ErrorCategory::Timeout,
                        "Write session initialization timed out",
                    ))??
                }
            };
            let handle = sessions.acquire(&summary.session_id).await;
            let result = match &handle {
                Ok(handle) => match guard.reauthorize_write(operation, &profile).await {
                    Ok(()) => execute(handle.clone()).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(Error::new(error.code(), error.category(), "The write session is unavailable")),
            };
            let retry_cleanup = match tokio::time::timeout(
                crate::tools::write_transaction::TERMINAL_BUDGET,
                sessions.disconnect(&summary.connection_id),
            )
            .await
            {
                Ok(Ok(_)) => false,
                Ok(Err(error)) if error.code() == ErrorCode::SESSION_NOT_FOUND => false,
                _ => true,
            };
            if retry_cleanup {
                tracing::warn!("MCP write session cleanup is continuing until closure is confirmed");
                tokio::spawn(async move {
                    let _permit = permit;
                    let _lifecycle = lifecycle;
                    close_unsettled_session(&sessions, summary.connection_id, handle.as_ref().ok()).await;
                });
            }
            result
        })
        .await
        .map_err(|_| Error::internal("The MCP write session task failed"))?
    }

    async fn run_leased<T, F, Fut>(lease: LeasedSession, operation: &F) -> Result<T>
    where
        F: Fn(SessionHandle) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let LeasedSession {
            handle, _activity, ..
        } = lease;
        operation(handle).await
    }

    async fn invalidate_session(&self, profile: &ConnectionProfile, session_id: &SessionId) {
        if let Some(slot) = self.guard.slot(profile) {
            let _connect = slot.connect.lock().await;
            if slot
                .cache()
                .is_some_and(|cache| cache.session_id == *session_id)
                && let Some(task) = self.guard.disconnect(&slot)
            {
                let _ = task.await;
            }
        }
    }

    fn native_read_lifecycle(&self) -> Result<tokio::sync::OwnedRwLockReadGuard<()>> {
        let closing =
            || Error::failed_precondition(ErrorCode::MCP_INTERNAL, "The MCP server is closing");
        let lifecycle = self
            .native_lifecycle
            .clone()
            .try_read_owned()
            .map_err(|_| closing())?;
        if self.semaphore.is_closed() {
            return Err(closing());
        }
        Ok(lifecycle)
    }

    async fn settle_retired_sqlserver_session(
        &self,
        profile: &ConnectionProfile,
        session_id: &SessionId,
        connection_id: &ConnectionId,
    ) {
        self.invalidate_session(profile, session_id).await;
        // A concurrent profile revision can remove the cache slot first. The
        // original connection identity still joins the manager's native close.
        self.queries.remove_session(session_id);
        close_unsettled_session(&self.sessions, *connection_id, None).await;
    }

    /// 取一个进程级并发许可；满了就排队等待（不是失败）。
    pub async fn acquire_permit(&self) -> Result<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore)
            .acquire_owned()
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::MCP_INTERNAL,
                    ErrorCategory::Internal,
                    "The concurrency semaphore is closed",
                )
            })
    }

    /// 关闭全部会话并清理查询登记，供进程退出（EOF / SIGINT / SIGTERM）调用。
    pub async fn close_all(&self) {
        self.semaphore.close();
        let _drained = self.native_lifecycle.write().await;
        let cleanup = {
            let _read = self.guard.profile_reads.lock().await;
            self.guard.closed.store(true, Ordering::Relaxed);
            self.guard.sync_slots(None)
        };
        for task in cleanup {
            let _ = task.await;
        }
        self.sessions.close_all().await;
        tracing::info!("All MCP sessions have been closed");
    }

    async fn cached_handle(&self, slot: &Arc<Slot>) -> Option<LeasedSession> {
        // Keep execution, cursor consumption and retirement exclusive per physical session.
        let cached = slot.cache()?;
        let activity = cached.activity.lock_owned().await;
        if slot
            .cache()
            .is_none_or(|current| current.session_id != cached.session_id)
        {
            return None;
        }
        match self.sessions.acquire(&cached.session_id).await {
            Ok(handle) if !handle.is_disconnecting() => Some(LeasedSession {
                handle,
                slot: Arc::clone(slot),
                _activity: activity,
            }),
            _ => {
                // acquire() hides retiring sessions, but their connection IDs
                // still identify SessionManager entries that need disconnect().
                drop(activity);
                if let Some(cleanup) = self.guard.disconnect(slot) {
                    let _ = cleanup.await;
                }
                None
            }
        }
    }
}

/// 该错误是否明确表示「会话/连接已经不在了」。
///
/// 只覆盖明确信号：`session.not_found`、`transport.failed`、分类 `Unavailable`，
/// 以及驱动自定义的 `*.session_closed`（SQLite 关闭后返回 `sqlite.session_closed`，
/// 见 `crates/drivers/sqlite/src/session.rs:172-205`）。保守是刻意的：把语法错误也
/// 当断连去重试，会让「同一条 SQL 跑两遍」成为默认行为。
pub(crate) fn is_stale_session_error(error: &Error) -> bool {
    if error.code() == ErrorCode::SESSION_NOT_FOUND || error.code() == ErrorCode::TRANSPORT_FAILED {
        return true;
    }
    if error.category() == ErrorCategory::Unavailable {
        return true;
    }
    error.code().as_str().ends_with(".session_closed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_common::QueryId;
    use sqarvo_driver_api::ExecuteRequest;
    use sqarvo_local_store::CredentialStore;
    use sqarvo_local_store::MemoryCredentialStore;

    const PASSWORD: &str = "sup3r-s3cret-pw";

    #[test]
    fn metadata_scope_validates_names_for_the_bound_driver() {
        let scope = MetadataScope::Database {
            database: " ",
            schema: "  ",
            table: Some("   "),
        };
        assert_eq!(scope.database_for_driver(true).unwrap(), Some(" "));
        assert_eq!(
            scope.database_for_driver(false).unwrap_err().code(),
            ErrorCode::MCP_INVALID_ARGUMENT
        );
        for table in ["", "bad\0name"] {
            let invalid = MetadataScope::Database {
                database: "fixture",
                schema: " ",
                table: Some(table),
            };
            assert_eq!(
                invalid.database_for_driver(true).unwrap_err().code(),
                ErrorCode::MCP_INVALID_ARGUMENT
            );
        }
    }

    /// 「不会有人监听」的本机端口：先绑定再释放，避免撞上真实服务。
    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        port
    }

    fn sqlite_config(path: &std::path::Path) -> ValidatedConfig {
        let json = serde_json::json!({
            "connections": [{
                "alias": "dev",
                "driver_id": "sqlite",
                "host": path.display().to_string(),
                "port": 0,
                "enabled": true,
                "properties": { "read_only": "false" }
            }]
        });
        crate::config::parse(&json.to_string())
            .expect("解析")
            .validate()
            .expect("校验")
    }

    fn mariadb_config(port: u16) -> (ValidatedConfig, String) {
        let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
        let json = serde_json::json!({
            "connections": [{
                "alias": "prod",
                "driver_id": "mariadb",
                "host": "127.0.0.1",
                "port": port,
                "username": "app_user",
                "credential_ref": reference,
                "enabled": true,
                "properties": { "connect_timeout_ms": "1000" }
            }]
        });
        let validated = crate::config::parse(&json.to_string())
            .expect("解析")
            .validate()
            .expect("校验");
        (validated, reference)
    }

    fn service(
        validated: ValidatedConfig,
        credentials: Arc<MemoryCredentialStore>,
    ) -> crate::profile_access::TestAccess {
        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let sessions = Arc::new(SessionManager::with_credential_store(registry, credentials));
        crate::profile_access::service(validated, sessions)
    }

    #[tokio::test]
    async fn list_connections_does_not_open_a_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let statuses = service.statuses().await.expect("查询连接状态");
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].alias, "dev");
        assert_eq!(statuses[0].connection_status, "not_connected");
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn shared_profiles_without_an_mcp_policy_are_discoverable_but_cannot_execute() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(
            sqlite_config(&dir.path().join("test.db")),
            Arc::new(MemoryCredentialStore::new()),
        );
        let mut profile = service.store.list().unwrap().remove(0);
        profile.params.driver_id = sqarvo_driver_api::DriverId::new("postgresql").unwrap();
        profile.params.host = "127.0.0.1".to_owned();
        profile.params.port = 1;
        profile.params.properties.clear();
        profile.file_path.clear();
        let revision = profile.revision;
        let profile = service.store.save(profile, Some(revision)).unwrap();
        let statuses = service.statuses().await.unwrap();
        assert_eq!(statuses[0].driver_id, "postgresql");
        assert_eq!(statuses[0].connection_status, "not_connected");
        service
            .store
            .set_mcp_access(sqarvo_local_store::McpAccessPolicy {
                enabled: true,
                read_only: false,
            })
            .unwrap();

        for operation in [
            OperationType::Read,
            OperationType::Insert,
            OperationType::Update,
            OperationType::Delete,
            OperationType::Ddl,
        ] {
            let error = service
                .guard()
                .authorize_profile(operation, "dev")
                .await
                .unwrap_err();
            assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
            let error = service
                .guard()
                .reauthorize_profile(operation, &profile)
                .await
                .unwrap_err();
            assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        }
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn mysql_writes_require_separate_revision_authorization_even_for_insert() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(
            sqlite_config(&dir.path().join("test.db")),
            Arc::new(MemoryCredentialStore::new()),
        );
        let mut profile = service.store.list().unwrap().remove(0);
        profile.params.driver_id = sqarvo_driver_api::DriverId::new("mysql").unwrap();
        profile.params.host = "127.0.0.1".to_owned();
        profile.params.port = 1;
        profile.params.properties.clear();
        profile.file_path.clear();
        let revision = profile.revision;
        let profile = service.store.save(profile, Some(revision)).unwrap();
        service
            .store
            .set_mcp_access(sqarvo_local_store::McpAccessPolicy {
                enabled: true,
                read_only: false,
            })
            .unwrap();
        let config = serde_json::json!({"mariadb_write_profiles": {profile.profile_id.to_string(): profile.revision}});
        let access = AccessService::with_session_manager(
            Arc::new(
                crate::config::parse(&config.to_string())
                    .unwrap()
                    .validate()
                    .unwrap(),
            ),
            Arc::clone(service.session_manager()),
            service.store.clone(),
        )
        .unwrap();
        let error = access
            .run_write("dev", OperationType::Insert, |_| async { Ok(()) })
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        assert_eq!(access.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn first_use_connects_lazily_and_reuses_the_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));

        let first = service.session("dev").await.expect("建立会话");
        assert_eq!(
            service.statuses().await.expect("查询连接状态")[0].connection_status,
            "connected"
        );
        let second = service.session("dev").await.expect("复用会话");
        assert_eq!(first.summary().session_id, second.summary().session_id);
        assert_eq!(
            service.session_manager().active_count().await,
            1,
            "同一 alias 不得建立第二条会话"
        );

        service.close_all().await;
        assert!(service.guard.slots().is_empty());
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn unauthorized_aliases_are_rejected_without_touching_the_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let json = serde_json::json!({
            "connections": [{
                "alias": "off",
                "driver_id": "sqlite",
                "host": dir.path().join("off.db").display().to_string(),
                "port": 0,
                "enabled": false
            }]
        });
        let config = crate::config::parse(&json.to_string())
            .expect("解析")
            .validate()
            .expect("校验");
        let service = service(config, Arc::new(MemoryCredentialStore::new()));

        service
            .store
            .set_mcp_access(sqarvo_local_store::McpAccessPolicy::default())
            .expect("撤销全局策略");
        let error = service.session("off").await.expect_err("未启用必须拒绝");
        assert_eq!(error.code(), ErrorCode::MCP_CONNECTION_DENIED);
        let error = service
            .session("nope")
            .await
            .expect_err("全局关闭不披露名称");
        assert_eq!(error.code(), ErrorCode::MCP_CONNECTION_DENIED);
        let error = service.statuses().await.expect_err("全局关闭不披露列表");
        assert_eq!(error.code(), ErrorCode::MCP_CONNECTION_DENIED);
    }

    #[tokio::test]
    async fn changed_or_deleted_profile_revokes_an_existing_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        service.session("dev").await.expect("连接档案");
        let mut profile = service.store.list().unwrap().pop().unwrap();
        let id = profile.profile_id;
        profile.name = "renamed".to_owned();
        let revision = profile.revision;
        let updated = service.store.save(profile, Some(revision)).expect("改名");
        let old_name = service.session("dev").await.expect_err("旧名称已失效");
        assert_eq!(old_name.code(), ErrorCode::MCP_CONNECTION_NOT_FOUND);
        let new_session = service.session(&id.to_string()).await.expect("连接新修订");
        let renamed = service.session("renamed").await.expect("使用新名称");
        assert_eq!(
            new_session.summary().session_id,
            renamed.summary().session_id
        );
        assert_eq!(service.session_manager().active_count().await, 1);
        service
            .store
            .delete(id, updated.revision)
            .expect("删除档案");
        let error = service.session(&id.to_string()).await.expect_err("已删除");
        assert_eq!(error.code(), ErrorCode::MCP_CONNECTION_NOT_FOUND);
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn new_profiles_and_ambiguous_names_and_read_only_are_checked_live() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let mut another = service.store.list().unwrap().pop().unwrap();
        another.profile_id = Uuid::nil();
        another.revision = 0;
        another.params.host = dir.path().join("new.db").display().to_string();
        another.file_path.clone_from(&another.params.host);
        let saved = service.store.save(another, None).expect("新增同名档案");
        assert_eq!(service.statuses().await.expect("显示新增档案").len(), 2);
        let error = service.session("dev").await.expect_err("名称歧义");
        assert_eq!(error.code(), ErrorCode::PROFILE_AMBIGUOUS_NAME);
        service
            .session(&saved.profile_id.to_string())
            .await
            .expect("新增档案可按 UUID 建连");

        let invalid_policy = service
            .store
            .set_mcp_access(sqarvo_local_store::McpAccessPolicy {
                enabled: false,
                read_only: false,
            });
        assert!(invalid_policy.is_err(), "关闭总开关时不得关闭只读");

        for (enabled, read_only) in [(false, true), (true, true), (true, false)] {
            service
                .store
                .set_mcp_access(sqarvo_local_store::McpAccessPolicy { enabled, read_only })
                .expect("切换全局策略");
            for operation in [
                OperationType::Read,
                OperationType::Insert,
                OperationType::Update,
                OperationType::Delete,
            ] {
                let result = service.guard().authorize_request(operation, None).await;
                let allowed = enabled && (!read_only || operation == OperationType::Read);
                assert_eq!(
                    result.is_ok(),
                    allowed,
                    "enabled={enabled}, read_only={read_only}, {operation:?}"
                );
                if let Err(error) = result
                    && enabled
                    && read_only
                {
                    assert!(error.to_string().contains("turn off Read-only"));
                }
            }
        }
    }

    struct DelayedDriver {
        sqlite: Arc<dyn sqarvo_driver_api::Driver>,
        entered: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl sqarvo_driver_api::Driver for DelayedDriver {
        fn descriptor(&self) -> &sqarvo_driver_api::DriverDescriptor {
            self.sqlite.descriptor()
        }

        async fn test_connection(
            &self,
            params: &sqarvo_driver_api::ConnectionParams,
            secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<sqarvo_driver_api::ConnectionTestReport> {
            self.sqlite.test_connection(params, secret).await
        }

        async fn connect(
            &self,
            params: &sqarvo_driver_api::ConnectionParams,
            secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<Box<dyn sqarvo_driver_api::DriverSession>> {
            self.entered.notify_one();
            self.resume.notified().await;
            self.sqlite.connect(params, secret).await
        }
    }

    #[tokio::test]
    async fn a_connection_finishing_after_its_profile_is_deleted_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let config = sqlite_config(&dir.path().join("test.db"));
        let sqlite_id = sqarvo_driver_api::DriverId::new("sqlite").unwrap();
        let driver = Arc::new(DelayedDriver {
            sqlite: DriverRegistry::with_builtin_drivers()
                .get(&sqlite_id)
                .unwrap(),
            entered: tokio::sync::Notify::new(),
            resume: tokio::sync::Notify::new(),
        });
        let mut registry = DriverRegistry::new();
        registry.register(driver.clone()).unwrap();
        let sessions = Arc::new(SessionManager::with_credential_store(
            Arc::new(registry),
            Arc::new(MemoryCredentialStore::new()),
        ));
        let service = crate::profile_access::service(config, sessions);
        let profile = service
            .store
            .snapshot()
            .unwrap()
            .resolve("dev")
            .unwrap()
            .clone();

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(service.session("dev"), async {
                driver.entered.notified().await;
                service
                    .store
                    .delete(profile.profile_id, profile.revision)
                    .unwrap();
                assert_eq!(service.statuses().await.unwrap(), []);
                driver.resume.notify_one();
            });
            let error = result.expect_err("the retired connection must not be leased");
            while service.session_manager().active_count().await != 0 {
                tokio::task::yield_now().await;
            }
            error
        })
        .await
        .unwrap();
        assert_eq!(error.code(), ErrorCode::PROFILE_REVISION_CONFLICT);
    }

    #[tokio::test]
    async fn read_retry_never_follows_a_reused_name_to_another_profile() {
        let dir = tempfile::tempdir().unwrap();
        let config = sqlite_config(&dir.path().join("first.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let original = service
            .store
            .snapshot()
            .unwrap()
            .resolve("dev")
            .unwrap()
            .clone();
        let calls = std::cell::Cell::new(0);
        let result = service
            .run("dev", |_| async {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    let mut renamed = original.clone();
                    renamed.name = "renamed".into();
                    service
                        .store
                        .save(renamed, Some(original.revision))
                        .unwrap();
                    let mut another = original.clone();
                    another.profile_id = Uuid::nil();
                    another.revision = 0;
                    another.params.host = dir.path().join("second.db").display().to_string();
                    another.file_path.clone_from(&another.params.host);
                    service.store.save(another, None).unwrap();
                }
                Err::<(), _>(Error::not_found(
                    ErrorCode::SESSION_NOT_FOUND,
                    "test disconnect",
                ))
            })
            .await;
        assert_eq!(
            result.unwrap_err().code(),
            ErrorCode::PROFILE_REVISION_CONFLICT
        );
        assert_eq!(calls.get(), 1);
        assert!(!dir.path().join("second.db").exists());
    }

    #[tokio::test]
    async fn generated_target_names_are_not_exposed_as_display_names() {
        let (config, _) = mariadb_config(closed_port());
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let mut profile = service
            .store
            .snapshot()
            .unwrap()
            .resolve("prod")
            .unwrap()
            .clone();
        profile.name = "app_user@127.0.0.1".into();
        let profile = service
            .store
            .save(profile.clone(), Some(profile.revision))
            .unwrap();
        let entries = service.statuses().await.unwrap();
        assert_eq!(entries[0].display_name, "Unnamed connection");
        assert_eq!(entries[0].alias, profile.profile_id.to_string());
    }

    #[tokio::test]
    async fn revocation_denies_new_requests_while_an_authorized_operation_finishes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let entered = tokio::sync::Notify::new();
        let resume = tokio::sync::Notify::new();
        let operation = service.run("dev", |handle| {
            let entered = &entered;
            let resume = &resume;
            async move {
                entered.notify_one();
                resume.notified().await;
                handle
                    .execute(ExecuteRequest {
                        query_id: QueryId::new(),
                        sql: "SELECT 42".to_owned(),
                        max_rows: Some(1),
                        timeout: None,
                    })
                    .await
            }
        });
        let revoke = async {
            entered.notified().await;
            service
                .store
                .set_mcp_access(sqarvo_local_store::McpAccessPolicy::default())
                .expect("撤销全局访问");
            let error = service.statuses().await.expect_err("后续请求立即拒绝");
            assert_eq!(error.code(), ErrorCode::MCP_CONNECTION_DENIED);
            assert_eq!(service.session_manager().active_count().await, 1);
            resume.notify_one();
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(operation, revoke)
        })
        .await
        .expect("撤销不等待在途请求");
        result.expect("已获授权的在途请求可继续使用其物理连接");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while service.session_manager().active_count().await != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("在途请求结束后关闭会话");
    }

    #[tokio::test]
    async fn connection_failure_is_classified_and_never_echoes_the_password() {
        let port = closed_port();
        let (config, reference) = mariadb_config(port);
        let credentials = Arc::new(MemoryCredentialStore::new());
        credentials
            .set(&reference, &sqarvo_driver_api::Secret::new(PASSWORD))
            .expect("写入内存凭据");
        let service = service(config, Arc::clone(&credentials));

        let error = service
            .session("prod")
            .await
            .expect_err("端口无人监听，连接必然失败");
        let status = &service.statuses().await.expect("查询连接状态")[0];
        assert_eq!(status.connection_status, "failed");
        assert!(status.last_error_code.is_some());
        assert!(
            !error.message().contains(PASSWORD) && !format!("{error:?}").contains(PASSWORD),
            "错误文案不得包含密码"
        );
        assert!(!format!("{status:?}").contains(PASSWORD));
        // 失败后允许重试：状态机不是终态。
        assert!(service.session("prod").await.is_err());
    }

    #[tokio::test]
    async fn missing_credential_is_reported_as_not_found() {
        let port = closed_port();
        let (config, _) = mariadb_config(port);
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let error = service.session("prod").await.expect_err("凭据不存在");
        assert_eq!(error.code(), ErrorCode::CREDENTIAL_NOT_FOUND);
        assert_eq!(
            service.statuses().await.expect("查询连接状态")[0].connection_status,
            "failed"
        );
        assert_eq!(
            service.statuses().await.expect("查询连接状态")[0].last_error_code,
            Some("credential.not_found")
        );
    }

    #[tokio::test]
    async fn lost_session_is_reconnected_once_and_retried() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));

        // 先建立会话，再从句柄上把驱动会话关掉：管理器仍持有它，驱动已拒绝执行。
        let handle = service.session("dev").await.expect("建立会话");
        let stale_id = handle.summary().session_id;
        handle.close().await.expect("关闭驱动会话");

        let statements = service
            .run("dev", |handle| async move {
                handle
                    .execute(ExecuteRequest {
                        query_id: QueryId::new(),
                        sql: "SELECT 1".to_owned(),
                        max_rows: Some(1),
                        timeout: None,
                    })
                    .await
                    .map(|start| start.statements.len())
            })
            .await
            .expect("断连后应重连并重试成功");
        assert_eq!(statements, 1);
        assert_eq!(
            service.statuses().await.expect("查询连接状态")[0].connection_status,
            "connected"
        );
        let fresh = service.session("dev").await.expect("复用新会话");
        assert_ne!(fresh.summary().session_id, stale_id, "必须是重连后的新会话");
        assert_eq!(service.session_manager().active_count().await, 1);
    }

    #[tokio::test]
    async fn write_lease_rejects_read_only_and_propagates_disconnect_without_replay() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));

        let denied = service
            .run_write("dev", OperationType::Insert, |_| async {
                unreachable!("read-only requests cannot obtain a write lease")
            })
            .await;
        let denied: Result<()> = denied;
        assert!(denied.is_err());
        assert_eq!(service.session_manager().active_count().await, 0);

        service
            .store
            .set_mcp_access(sqarvo_local_store::McpAccessPolicy {
                enabled: true,
                read_only: false,
            })
            .expect("开启写入");
        let error = service
            .run_write("dev", OperationType::Insert, |handle| async move {
                handle.close().await.expect("关闭驱动会话");
                handle
                    .execute(ExecuteRequest {
                        query_id: QueryId::new(),
                        sql: "SELECT 1".into(),
                        max_rows: Some(1),
                        timeout: None,
                    })
                    .await
            })
            .await
            .expect_err("断连应直接传给写入执行者");
        assert!(is_stale_session_error(&error));
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[tokio::test]
    async fn non_connection_errors_are_not_retried() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let error = service
            .run("dev", |_handle| async {
                Err::<(), _>(Error::invalid_argument(
                    ErrorCode::MCP_INVALID_ARGUMENT,
                    "参数非法",
                ))
            })
            .await
            .expect_err("业务错误原样返回");
        assert_eq!(error.code(), ErrorCode::MCP_INVALID_ARGUMENT);
    }

    #[tokio::test]
    async fn permits_cap_process_wide_concurrency() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        assert_eq!(service.limits().max_concurrency, 2);
        assert_eq!(service.queries().limits().max_concurrent, 2);

        let first = service.acquire_permit().await.expect("第一个许可");
        let second = service.acquire_permit().await.expect("第二个许可");
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            service.acquire_permit(),
        )
        .await;
        assert!(blocked.is_err(), "许可耗尽时必须排队，而不是无限放行");

        drop(first);
        let third = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            service.acquire_permit(),
        )
        .await
        .expect("释放后立刻可用")
        .expect("取得许可");
        drop((second, third));
    }

    #[tokio::test]
    async fn invalidate_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = sqlite_config(&dir.path().join("test.db"));
        let service = service(config, Arc::new(MemoryCredentialStore::new()));
        let handle = service.session("dev").await.expect("建立会话");
        let profile = service
            .guard
            .authorize_profile(OperationType::Read, "dev")
            .await
            .unwrap();
        service
            .invalidate_session(&profile, &handle.summary().session_id)
            .await;
        service
            .invalidate_session(&profile, &handle.summary().session_id)
            .await;
        assert_eq!(
            service.statuses().await.expect("查询连接状态")[0].connection_status,
            "not_connected"
        );
        assert_eq!(service.session_manager().active_count().await, 0);
    }

    #[test]
    fn stale_error_detection_is_conservative() {
        let stale = Error::not_found(ErrorCode::SESSION_NOT_FOUND, "会话不存在");
        assert!(is_stale_session_error(&stale));
        let transport = Error::new(
            ErrorCode::TRANSPORT_FAILED,
            ErrorCategory::Unavailable,
            "传输断开",
        );
        assert!(is_stale_session_error(&transport));
        let closed = Error::failed_precondition(
            ErrorCode::from_static("sqlite.session_closed"),
            "Session closed",
        );
        assert!(is_stale_session_error(&closed));
        let syntax = Error::invalid_argument(ErrorCode::MCP_SQL_PARSE, "语法错误");
        assert!(!is_stale_session_error(&syntax));
        let denied = Error::new(
            ErrorCode::MCP_CONNECTION_DENIED,
            ErrorCategory::PermissionDenied,
            "未授权",
        );
        assert!(!is_stale_session_error(&denied));
    }
}
