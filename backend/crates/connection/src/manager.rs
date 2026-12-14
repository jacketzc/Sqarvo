//! 会话管理器实现。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};

use sqarvo_common::{
    ConnectionId, Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId, TransactionId,
};
use sqarvo_driver_api::{
    BrowseOptions, Cell, ColumnChange, ColumnMeta, ConnectionParams, ConnectionTestReport, Ddl,
    DriverId, DriverSession, ExecuteRequest, ExecutionStart, InsertReport, InsertRowsRequest,
    IsolationLevel, MetadataProvider, ObjectFilter, ObjectListPage, ObjectNode, ObjectRef, Page,
    PageRequest, ParameterizedExecuteRequest, PrimaryKey, QueryEditTarget, QueryWriteGuard,
    ResultBatch, Row, RowChange, RowChangeCancel, RowChangeReport, RowChangeRequest, Secret,
    SessionContext, TableDataProvider, TablePage, TransactionOptions, Value,
};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{ConnectionProfile, CredentialStore, UnavailableCredentialStore};
use sqarvo_transaction::{Transaction, TransactionState};
use time::OffsetDateTime;
use tokio::sync::{Mutex, MutexGuard as ExecutionGuard, OwnedSemaphorePermit, RwLock, Semaphore};

use sqarvo_driver_api::ddl::{Change, compiler::Compiled};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::schema::{
    ChangeInspection, Execution, RecoveryMarker, SchemaTarget, Snapshot, Step,
};
use tokio_util::sync::CancellationToken;

use sqarvo_driver_api::metadata::{
    DescribedColumn, IndexDetail, MetadataRead, NativeTableDdl, TableConstraints, TableStatistics,
};

#[path = "table_snapshot.rs"]
mod table_snapshot;
pub use table_snapshot::TableSnapshotPage;

/// 会话当前事务的快照。
///
/// 供 `ConnectionService.ListSessions` 展示事务徽标（ADR 0017）：前端需要看到
/// 「有没有事务、哪个事务、什么隔离级别、是否只读、是否已失败」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionStatus {
    /// 事务 ID（由驱动签发）。
    pub transaction_id: TransactionId,
    /// 隔离级别。
    pub isolation: IsolationLevel,
    /// 是否只读事务。
    pub read_only: bool,
    /// 事务状态：进行中，或已失败（只能回滚）。
    pub state: TransactionState,
}

impl TransactionStatus {
    fn of(transaction: &Transaction) -> Self {
        Self {
            transaction_id: transaction.id(),
            isolation: transaction.isolation(),
            read_only: transaction.is_read_only(),
            state: transaction.state(),
        }
    }
}

/// 会话摘要，用于 `ConnectionService.ListSessions` 等只读场景。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// 连接 ID。
    pub connection_id: ConnectionId,
    /// 驱动会话 ID。
    pub session_id: SessionId,
    /// 驱动 ID。
    pub driver_id: DriverId,
    /// 用户可见名称。
    pub display_name: String,
    /// 能力名称列表。
    pub capabilities: Vec<&'static str>,
    /// 建立时间（UTC）。
    pub connected_at: OffsetDateTime,
    /// 当前打开的事务；未打开时为 `None`。
    ///
    /// 该字段是**快照**，不是连接时固定值：每次读取都从会话登记表现取。
    pub transaction: Option<TransactionStatus>,
}

/// 会话生命周期里的清理计数（进程内）。
///
/// 只增不减。`cleanup_failures` 非零表示有回滚或会话关闭未获确认。
#[derive(Debug, Default)]
struct CleanupCounters {
    forced_rollbacks: AtomicU64,
    cleanup_failures: AtomicU64,
}

struct UnconfirmedClose<'a>(Option<&'a AtomicU64>);

impl Drop for UnconfirmedClose<'_> {
    fn drop(&mut self) {
        if let Some(failures) = self.0 {
            failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

mod table_action;
pub use table_action::ImpactScope;

use table_action::{
    TableActionDomains, UNSETTLED_TABLE_ACTION, table_action_busy, table_action_unsettled,
};

struct BrowseEdit {
    domain: Arc<RwLock<u64>>,
    proof: QueryId,
    epoch: u64,
    object: ObjectRef,
    snapshot: Option<BrowseWriteSnapshot>,
}

struct BrowseWriteSnapshot {
    target: QueryEditTarget,
    rows: Vec<Row>,
}

impl BrowseWriteSnapshot {
    const MAX_BYTES: usize = 2 * 1024 * 1024;

    fn new(target: QueryEditTarget, rows: &[Row]) -> Option<Self> {
        let mut budget = Self::MAX_BYTES;
        for row in rows {
            budget = budget.checked_sub(Self::row_bytes(&target, row)?)?;
        }
        Some(Self {
            target,
            rows: rows.to_vec(),
        })
    }

    fn row_bytes(target: &QueryEditTarget, row: &[Cell]) -> Option<usize> {
        if row.len() != target.columns.len() {
            return None;
        }
        row.iter()
            .zip(&target.columns)
            .try_fold(0, |total, (cell, column)| {
                if cell.truncated {
                    return None;
                }
                let payload = match &cell.value {
                    Value::Text(value) | Value::Json(value) => value.len(),
                    Value::Bytes(value) => value.len(),
                    Value::Decimal(value) => value.unscaled().len(),
                    Value::Float(value) if !value.is_finite() => return None,
                    Value::Unsupported { .. } | Value::Array(_) => return None,
                    _ => 0,
                };
                Some(
                    total
                        + std::mem::size_of::<ColumnChange>().max(std::mem::size_of::<Cell>())
                        + column.name.len()
                        + payload,
                )
            })
    }

    fn guard(&self, changes: &[RowChange]) -> Result<(QueryWriteGuard, Vec<usize>)> {
        let key_positions = self
            .target
            .primary_key
            .columns
            .iter()
            .map(|key| {
                self.target
                    .columns
                    .iter()
                    .position(|column| column.name == key.name)
                    .ok_or_else(browse_values_unavailable)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut distinct = HashSet::new();
        let mut positions = Vec::with_capacity(changes.len());
        let originals = changes
            .iter()
            .map(|change| {
                let key = change.key();
                let (index, row) = self
                    .rows
                    .iter()
                    .enumerate()
                    .find(|(_, row)| {
                        !row.is_empty()
                            && key_positions.len() == key.values.len()
                            && key_positions
                                .iter()
                                .zip(&key.values)
                                .all(|(&index, value)| &row[index].value == value)
                    })
                    .ok_or_else(browse_values_unavailable)?;
                if !distinct.insert(index) {
                    return Err(sqarvo_driver_api::table_data::invalid_change(
                        "A browse edit batch cannot change the same row twice",
                    ));
                }
                positions.push(index);
                Ok(self
                    .target
                    .columns
                    .iter()
                    .zip(row)
                    .map(|(column, cell)| ColumnChange {
                        column: column.name.clone(),
                        value: cell.value.clone(),
                    })
                    .collect())
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((
            QueryWriteGuard {
                target: self.target.clone(),
                originals,
            },
            positions,
        ))
    }

    fn renew(
        &mut self,
        positions: &[usize],
        report: &RowChangeReport,
        rows: Vec<Option<Row>>,
    ) -> Vec<(usize, Row)> {
        let mut rows = rows.into_iter();
        for result in &report.results {
            let renewed = rows.next().flatten();
            if result.outcome.is_applied()
                && let Some(&position) = positions.get(result.index)
            {
                self.rows[position] = renewed.unwrap_or_default();
            }
        }
        let mut budget = Self::MAX_BYTES;
        for row in &mut self.rows {
            match Self::row_bytes(&self.target, row).and_then(|size| budget.checked_sub(size)) {
                Some(remaining) => budget = remaining,
                None => row.clear(),
            }
        }
        report
            .results
            .iter()
            .filter(|result| result.outcome.is_applied())
            .filter_map(|result| {
                let row = self.rows.get(*positions.get(result.index)?)?;
                (!row.is_empty()).then(|| (result.index, row.clone()))
            })
            .collect()
    }
}

fn browse_values_unavailable() -> Error {
    Error::failed_precondition(
        ErrorCode::TABLE_DATA_READ_ONLY,
        "Original values are unavailable for this table edit. Refresh the table before editing",
    )
}

struct Session {
    params: Arc<ConnectionParams>,
    profile: Option<Arc<ConnectionProfile>>,
    catalog_connection: bool,
    summary: SessionSummary,
    driver: Arc<dyn DriverSession>,
    ddl: bool,
    schema: Option<Arc<SchemaBinding>>,
    /// 会话级执行锁：同一会话只允许一条在途语句（ADR 0008）。
    execution: Arc<Mutex<()>>,
    query_edit: Arc<StdMutex<Option<QueryEdit>>>,
    table_action_epoch: Arc<RwLock<u64>>,
    table_action_domains: Arc<TableActionDomains>,
    table_action_scope_known: bool,
    legacy_edit_epoch: Option<u64>,
    browse_edit: Arc<StdMutex<Option<BrowseEdit>>>,
    // Hide the closing session from ordinary lookups while keeping it available to Disconnect.
    query_lifecycle: Arc<QueryLifecycle>,
    disconnect_result: Mutex<Option<SessionSummary>>,
    /// 会话内唯一打开的事务（ADR 0017 §3）。
    ///
    /// 这里刻意使用标准库互斥锁：临界区只有「读/写一个 `Option`」，
    /// 因此**任何持锁路径都不得 `.await`**（否则会占住 Tokio worker 并可能死锁）。
    transaction: Arc<StdMutex<Option<Transaction>>>,
}

/// 取事务登记锁；毒化只可能来自持锁期间 panic，登记表本身仍一致，按 inner 继续。
fn lock_transactions(slot: &StdMutex<Option<Transaction>>) -> MutexGuard<'_, Option<Transaction>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn lock_structure_close(session: &Session) -> Option<ExecutionGuard<'_, ()>> {
    let binding = session.schema.as_ref()?;
    binding.closed.store(true, Ordering::Release);
    Some(session.execution.lock().await)
}

impl Session {
    /// 生成摘要快照：基础字段克隆，事务字段现取。
    fn snapshot(&self) -> SessionSummary {
        let mut summary = self.summary.clone();
        summary.transaction = self.transaction_status();
        summary
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        lock_transactions(&self.transaction)
            .as_ref()
            .map(TransactionStatus::of)
    }

    fn holds_transaction(&self, transaction_id: &TransactionId) -> bool {
        lock_transactions(&self.transaction)
            .as_ref()
            .is_some_and(|open| open.id() == *transaction_id)
    }

    fn handle(&self) -> SessionHandle {
        SessionHandle {
            params: Arc::clone(&self.params),
            profile: self.profile.clone(),
            catalog_connection: self.catalog_connection,
            summary: self.summary.clone(),
            session: Arc::clone(&self.driver),
            ddl: self.ddl,
            schema: self.schema.clone(),
            execution: Arc::clone(&self.execution),
            query_edit: Arc::clone(&self.query_edit),
            table_action_epoch: Arc::clone(&self.table_action_epoch),
            table_action_domains: Arc::clone(&self.table_action_domains),
            table_action_scope_known: self.table_action_scope_known,
            legacy_edit_epoch: self.legacy_edit_epoch,
            browse_edit: Arc::clone(&self.browse_edit),
            query_lifecycle: Arc::clone(&self.query_lifecycle),
            transaction: Arc::clone(&self.transaction),
        }
    }
}

/// 可执行会话句柄。
///
/// 由 [`SessionManager::acquire`] 获取；内部持有会话级执行锁，`execute` / `fetch`、
/// 浏览（`browse`）与元数据查询（`list_children` / `columns` / `primary_key` /
/// `table_primary_key`）都串行执行，`cancel` 不取锁以便在执行中生效。
#[derive(Clone)]
pub struct SessionHandle {
    params: Arc<ConnectionParams>,
    profile: Option<Arc<ConnectionProfile>>,
    catalog_connection: bool,
    summary: SessionSummary,
    session: Arc<dyn DriverSession>,
    ddl: bool,
    schema: Option<Arc<SchemaBinding>>,
    execution: Arc<Mutex<()>>,
    query_lifecycle: Arc<QueryLifecycle>,
    query_edit: Arc<StdMutex<Option<QueryEdit>>>,
    table_action_epoch: Arc<RwLock<u64>>,
    table_action_domains: Arc<TableActionDomains>,
    table_action_scope_known: bool,
    legacy_edit_epoch: Option<u64>,
    browse_edit: Arc<StdMutex<Option<BrowseEdit>>>,
    transaction: Arc<StdMutex<Option<Transaction>>>,
}

#[derive(Default)]
struct QueryLifecycle {
    disconnecting: CancellationToken,
    // Disconnect waits for the owner of a dispatched Execute without waiting for
    // unrelated operations or for requests queued on the execution lock.
    owner: Mutex<()>,
}

/// Exclusive ownership of an ordinary Execute until its reply is handed off or released.
pub struct QueryExecution<'a> {
    handle: &'a SessionHandle,
    _owner: ExecutionGuard<'a, ()>,
    _execution: ExecutionGuard<'a, ()>,
    unsettled: Option<QueryId>,
}

impl QueryExecution<'_> {
    /// Read the native catalog while the query lease excludes session context changes.
    pub async fn script_catalog(&self) -> Result<Option<String>> {
        Ok(self.handle.session.session_context().await?.default_catalog)
    }

    /// Run the catalog switch and Execute under the same session lease.
    pub async fn execute(
        &mut self,
        request: ExecuteRequest,
        catalog: Option<&str>,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        self.unsettled = Some(request.query_id);
        self.handle
            .execute_locked(request, catalog, false, Some(cancel))
            .await
    }

    /// Enqueue the authorized script and retain this lease's settlement ownership.
    pub fn dispatch_script(
        &mut self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<impl Future<Output = Result<ExecutionStart>> + use<>> {
        check_execute_cancellation(Some(&cancel))?;
        self.handle.edit_slot().take();
        let id = request.query_id;
        let receipt = self.handle.session.dispatch_script(request, cancel)?;
        self.unsettled = Some(id);
        let handle = self.handle.clone();
        Ok(async move {
            let result = receipt.await;
            if let Err(error) = &result {
                handle.observe_transaction_error(error);
            }
            result
        })
    }

    /// Release an unpublished result and discard its result-edit proof.
    pub async fn discard(&self, id: &QueryId) -> Result<()> {
        self.handle.discard_edit_target(id);
        match self.handle.session.close_query(id).await {
            Err(error) if error.code() == ErrorCode::QUERY_NOT_FOUND => Ok(()),
            result => result,
        }
    }

    /// The driver acknowledged the failure or release, or the cursor was handed off.
    pub fn settled(&mut self) {
        self.unsettled = None;
    }

    /// Stop admission and retire a physical session with unconfirmed cleanup.
    pub fn retire_unsettled(&mut self) -> bool {
        if let Some(id) = self.unsettled.take() {
            self.handle.discard_edit_target(&id);
            self.handle.query_lifecycle.disconnecting.cancel();
            self.handle.session.retire_unsettled_operation();
            true
        } else {
            false
        }
    }
}

impl Drop for QueryExecution<'_> {
    fn drop(&mut self) {
        self.retire_unsettled();
    }
}

fn check_execute_cancellation(cancel: Option<&QueryCancellation>) -> Result<()> {
    if cancel.is_some_and(QueryCancellation::is_cancelled) {
        return Err(Error::new(
            ErrorCode::QUERY_CANCELLED,
            ErrorCategory::Cancelled,
            "Query canceled",
        ));
    }
    Ok(())
}

/// Verified profile ownership of a structure-purpose session.
pub struct SchemaBinding {
    profile: Arc<ConnectionProfile>,
    epoch: AtomicU64,
    closed: AtomicBool,
    _slot: OwnedSemaphorePermit,
}

impl SchemaBinding {
    /// Profile as resolved by the local authenticated server.
    pub fn profile(&self) -> &ConnectionProfile {
        &self.profile
    }

    /// The current catalog context generation.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
}

/// A structure-only guard holding the existing physical-session execution lock.
pub struct SchemaLease<'a> {
    _guard: ExecutionGuard<'a, ()>,
    session: &'a dyn DriverSession,
}

impl SchemaLease<'_> {
    /// Preview proven read-only SQL on the same leased physical session.
    pub async fn preview_view_data(
        &self,
        request: sqarvo_driver_api::view_preview::Request,
    ) -> Result<sqarvo_driver_api::view_preview::Output> {
        self.session.preview_view_data(request).await
    }

    /// Read the target on the leased connection.
    pub async fn snapshot(&self, target: SchemaTarget) -> Result<Snapshot> {
        self.session.schema_snapshot(target).await
    }

    /// Check a typed action without any write dispatch.
    pub async fn inspect(&self, change: Change) -> Result<ChangeInspection> {
        self.session.schema_inspect(change).await
    }

    /// Compile executable SQL with the leased driver's dialect.
    pub fn compile(
        &self,
        change: &Change,
        snapshot: &Snapshot,
        inspection: &ChangeInspection,
    ) -> Result<Compiled> {
        self.session.schema_compile(change, snapshot, inspection)
    }

    /// Capture the scope and physical worker identity.
    pub async fn recovery_marker(&self) -> Result<RecoveryMarker> {
        self.session.schema_recovery_marker().await
    }

    /// Execute while holding the same physical session and generation.
    pub async fn apply(&self, steps: Vec<Step>, marker: RecoveryMarker) -> Result<Execution> {
        self.session.schema_apply(steps, marker).await
    }

    /// Enqueue an immutable plan before releasing an external authorization guard.
    pub fn dispatch_apply(
        &self,
        steps: Vec<Step>,
        marker: RecoveryMarker,
    ) -> Result<sqarvo_driver_api::schema::Dispatch> {
        self.session.dispatch_schema_apply(steps, marker)
    }
}

struct QueryEdit {
    table_action_epoch: u64,
    id: QueryId,
    target: QueryEditTarget,
    transaction: Option<TransactionId>,
    released: bool,
}

impl SessionHandle {
    /// Verify the saved script target and the connection profile used to open this session.
    pub fn matches_connection_target(&self, profile: &ConnectionProfile, catalog: &str) -> bool {
        if (self.profile.is_some() || self.catalog_connection)
            && !self.profile.as_ref().is_some_and(|bound| {
                bound.profile_id == profile.profile_id
                    && bound.revision == profile.revision
                    && bound.params == profile.params
            })
        {
            return false;
        }
        let params = &profile.params;
        if self.params.as_ref() == params {
            return true;
        }
        if self.catalog_connection && self.params.database.as_deref() == Some(catalog) {
            let mut expected = params.clone();
            expected.database = Some(catalog.to_owned());
            return self.params.as_ref() == &expected;
        }
        // SQLite defaults to writable when a saved profile omits read_only.
        // The desktop explicitly sends that default when opening a query tab.
        if params.driver_id.as_str() == "sqlite"
            && !params.properties.contains_key("read_only")
            && self.params.properties.get("read_only").map(String::as_str) == Some("false")
        {
            let mut expected = params.clone();
            expected
                .properties
                .insert("read_only".into(), "false".into());
            return self.params.as_ref() == &expected;
        }
        false
    }

    /// Profile binding, if this is a structure-purpose session.
    pub fn schema_binding(&self) -> Option<&SchemaBinding> {
        self.schema.as_deref()
    }

    /// Describe local field drafts using the same registered physical session.
    pub fn schema_field_capabilities(
        &self,
    ) -> Option<sqarvo_driver_api::schema::FieldCapabilities> {
        self.session.schema_field_capabilities()
    }

    /// Read a driver-consistent snapshot without changing the active catalog.
    pub async fn schema_snapshot(&self, target: SchemaTarget) -> Result<(Snapshot, u64)> {
        let _guard = self.execution.lock().await;
        let epoch = match &self.schema {
            Some(binding) if binding.closed.load(Ordering::Acquire) => {
                return Err(sqarvo_driver_api::schema::stale());
            }
            Some(binding) => binding.epoch(),
            None => 0,
        };
        Ok((self.session.schema_snapshot(target).await?, epoch))
    }

    /// Enter the structure-purpose session without making it usable by general SQL RPCs.
    pub async fn schema_lease(&self, generation: Option<u64>) -> Result<SchemaLease<'_>> {
        let guard = self.execution.lock().await;
        let binding = self.schema_binding().ok_or_else(|| {
            Error::failed_precondition(
                ErrorCode::SCHEMA_BLOCKED,
                "A validated structure session is required",
            )
        })?;
        if binding.closed.load(Ordering::Acquire)
            || generation.is_some_and(|current| binding.epoch() != current)
        {
            return Err(sqarvo_driver_api::schema::stale());
        }
        if self.transaction_status().is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::SCHEMA_BLOCKED,
                "A transaction is open",
            ));
        }
        Ok(SchemaLease {
            _guard: guard,
            session: self.session.as_ref(),
        })
    }

    /// 会话摘要快照（含当前事务）。
    #[must_use]
    pub fn summary(&self) -> SessionSummary {
        let mut summary = self.summary.clone();
        summary.transaction = self.transaction_status();
        summary
    }

    /// 当前事务快照；未打开事务时为 `None`。
    #[must_use]
    pub fn transaction(&self) -> Option<TransactionStatus> {
        self.transaction_status()
    }

    /// 驱动是否声明事务能力（`capabilities.names()` 含 `transactions`）。
    ///
    /// 能力声明先于调用：未声明就不发 `BEGIN`，也不把「驱动默认实现返回的
    /// capability.unsupported」当成用户可见的唯一信号。
    #[must_use]
    pub fn supports_transactions(&self) -> bool {
        self.summary.capabilities.contains(&"transactions")
    }

    /// 驱动是否声明库上下文能力（ADR 0030）。
    #[must_use]
    pub fn supports_session_context(&self) -> bool {
        self.summary.capabilities.contains(&"session_context")
    }

    /// 驱动是否声明切库能力（ADR 0030）。
    #[must_use]
    pub fn supports_catalog_switch(&self) -> bool {
        self.summary
            .capabilities
            .contains(&"session_catalog_switch")
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        lock_transactions(&self.transaction)
            .as_ref()
            .map(TransactionStatus::of)
    }

    /// Wait for the start of session teardown.
    pub async fn disconnecting(&self) {
        self.query_lifecycle.disconnecting.cancelled().await;
    }

    /// Whether the manager or the physical driver has stopped admitting work.
    #[must_use]
    pub fn is_disconnecting(&self) -> bool {
        self.query_lifecycle.disconnecting.is_cancelled() || self.session.is_retiring()
    }

    /// Await the driver's retirement notification without holding a session lock.
    pub async fn wait_unsettled_operation_retired(&self) -> bool {
        self.session.wait_unsettled_operation_retired().await
    }

    /// Acquire the ordinary Execute lease. The owner holds it through cursor handoff.
    pub async fn lock_query(&self) -> Result<QueryExecution<'_>> {
        let execution = self.execution.lock().await;
        let owner = self.query_lifecycle.owner.try_lock().map_err(|_| {
            Error::not_found(ErrorCode::SESSION_NOT_FOUND, "Session is disconnecting")
        })?;
        if self.is_disconnecting() {
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "Session is disconnecting",
            ));
        }
        Ok(QueryExecution {
            handle: self,
            _execution: execution,
            _owner: owner,
            unsettled: None,
        })
    }

    /// 执行 SQL，返回语句摘要与首批结果。
    pub async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        self.execute_in_catalog(request, None).await
    }

    /// 执行前把会话切到 `catalog`，再执行语句（ADR 0030）。
    ///
    /// 切库与执行在**同一把会话执行锁**内：中间插不进别人的语句，也不会出现
    /// 「切了库却没执行」或「执行了却没切库」的中间态。`catalog` 为 `None` / 空串
    /// 表示不改变会话当前库——与 v0.3 之前完全一致。
    ///
    /// 切库失败直接返回错误，语句**不发送**（绝不回落旧库）。
    pub async fn execute_in_catalog(
        &self,
        request: ExecuteRequest,
        catalog: Option<&str>,
    ) -> Result<ExecutionStart> {
        self.execute_checked_in_catalog(request, catalog, false)
            .await
    }

    /// Execute a generated plan, enforcing the physical driver's plan safeguards.
    pub async fn execute_explain_in_catalog(
        &self,
        request: ExecuteRequest,
        catalog: Option<&str>,
    ) -> Result<ExecutionStart> {
        self.execute_checked_in_catalog(request, catalog, true)
            .await
    }

    async fn execute_checked_in_catalog(
        &self,
        request: ExecuteRequest,
        catalog: Option<&str>,
        explain: bool,
    ) -> Result<ExecutionStart> {
        let _guard = self.execution.lock().await;
        self.execute_locked(request, catalog, explain, None).await
    }

    async fn execute_locked(
        &self,
        request: ExecuteRequest,
        catalog: Option<&str>,
        explain: bool,
        cancel: Option<QueryCancellation>,
    ) -> Result<ExecutionStart> {
        check_execute_cancellation(cancel.as_ref())?;
        if let Some(catalog) = catalog.filter(|name| !name.is_empty()) {
            self.session.use_catalog(catalog).await?;
        }
        self.edit_slot().take();
        // Raw SQL can detach/rebind the catalog behind a previously browsed page.
        self.browse_edit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        check_execute_cancellation(cancel.as_ref())?;
        let table_action_epoch = *self
            .table_action_epoch
            .try_read()
            .map_err(|_| table_action_busy())?;
        let id = request.query_id;
        let result = if let Some(cancel) = cancel {
            self.session.execute_cancellable(request, cancel).await
        } else if explain {
            self.session.execute_explain(request).await
        } else {
            self.session.execute(request).await
        };
        if let Err(error) = &result {
            // 驱动可能已经中止了事务（SQLite 自动回滚、MariaDB 事务丢失）：
            // 立刻把登记切到失败态，后续 Commit 不得再问驱动。
            self.observe_transaction_error(error);
        }
        let mut result = result;
        if let Ok(start) = &mut result {
            let transaction = self.transaction_status();
            if transaction
                .is_some_and(|open| open.read_only || open.state != TransactionState::Active)
            {
                start.edit_target = None;
            }
            if table_action_epoch == UNSETTLED_TABLE_ACTION {
                start.edit_target = None;
            }
            if let Some(target) = start.edit_target.clone() {
                self.retain_editor_scope(
                    id,
                    &target.object,
                    self.session.table_action_query_identity(&target),
                    true,
                )
                .await;
                *self.edit_slot() = Some(QueryEdit {
                    id,
                    table_action_epoch,
                    target,
                    transaction: transaction.map(|open| open.transaction_id),
                    released: start
                        .first_batch
                        .as_ref()
                        .is_none_or(|batch| !batch.has_more),
                });
            }
        }
        result
    }

    /// Dispatch a checked statement on an exclusively owned DDL session.
    pub fn dispatch_ddl(
        &self,
        request: ExecuteRequest,
    ) -> Result<sqarvo_driver_api::ddl::Dispatch> {
        if !self.ddl {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "DDL requires a dedicated schema management session",
            ));
        }
        self.session.dispatch_ddl(request)
    }

    /// Dispatch a transactional DDL commit on an exclusively owned session.
    ///
    /// The owner must close this session after the reply. It cannot return
    /// to the regular transaction or query paths.
    pub fn dispatch_ddl_commit(
        &self,
        id: TransactionId,
    ) -> Result<sqarvo_driver_api::ddl::Dispatch> {
        if !self.ddl {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "DDL requires a dedicated schema management session",
            ));
        }
        self.session.dispatch_ddl_commit(id)
    }

    /// Inspect schema dependencies using the same exclusive connection as execution.
    pub async fn inspect_ddl(
        &self,
        change: sqarvo_driver_api::ddl::Change,
    ) -> Result<sqarvo_driver_api::ddl::Inspection> {
        let _guard = self.execution.lock().await;
        self.session.inspect_ddl(change).await
    }

    /// Driver-selected grammar for structured DDL.
    pub fn ddl_syntax(&self) -> Option<sqarvo_driver_api::ddl::Syntax> {
        self.session.ddl_syntax()
    }

    /// Grammar for structured writes, when supported by the driver.
    pub fn write_dialect(&self) -> Option<sqarvo_driver_api::WriteDialect> {
        self.session.write_dialect()
    }

    /// Check a native insert inside the current session.
    pub async fn check_native_insert(
        &self,
        target: sqarvo_driver_api::InsertTarget,
    ) -> Result<bool> {
        let _guard = self.execution.lock().await;
        self.session.check_native_insert(target).await
    }

    /// Quote a single identifier through the current driver.
    pub fn quote_identifier(&self, name: &str) -> Option<String> {
        self.session.quote_identifier(name)
    }

    /// Execute a parameterized statement within the session execution lock.
    pub async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        let _guard = self.execution.lock().await;
        self.edit_slot().take();
        let result = self.session.execute_parameterized(request).await;
        if let Err(error) = &result {
            self.observe_transaction_error(error);
        }
        result
    }

    /// Enqueue a write on a disposable session with an active writable transaction.
    /// The caller must settle the command before reusing the session or close the session.
    pub fn dispatch_parameterized(
        &self,
        transaction: &TransactionId,
        request: ParameterizedExecuteRequest,
    ) -> Result<impl Future<Output = Result<ExecutionStart>> + Send + '_> {
        let guard = self.try_lock_dispatch()?;
        self.ensure_writable_transaction(Some(transaction))?;
        self.edit_slot().take();
        let reply = self.session.dispatch_parameterized(request)?;
        Ok(async move {
            let _guard = guard;
            let result = reply.await;
            if let Err(error) = &result {
                self.observe_transaction_error(error);
            }
            result
        })
    }

    fn try_lock_dispatch(&self) -> Result<ExecutionGuard<'_, ()>> {
        self.execution.try_lock().map_err(|_| {
            Error::resource_exhausted(
                ErrorCode::QUERY_LIMIT_REACHED,
                "The isolated session is already executing a command",
            )
        })
    }

    /// 会话的库上下文（ADR 0030）：与语句共用会话执行锁，不与在途查询交错。
    ///
    /// 只读，不改变会话状态；驱动未声明 `session_context` 能力时返回
    /// `capability.unsupported`。
    pub async fn session_context(&self) -> Result<SessionContext> {
        let _guard = self.execution.lock().await;
        self.session.session_context().await
    }

    /// 只切库、不执行语句（`ConnectionService.SetSessionContext`，ADR 0030）。
    ///
    /// 与 [`SessionHandle::execute_in_catalog`] 是同一把锁的两条入口：两者不会同时持有，
    /// 因此这里直接调用驱动，不能转调 `execute_in_catalog`（会自重入死锁）。
    pub async fn set_catalog(&self, catalog: &str) -> Result<()> {
        let _guard = self.execution.lock().await;
        if self
            .schema_binding()
            .is_some_and(|binding| binding.closed.load(Ordering::Acquire))
        {
            return Err(sqarvo_driver_api::schema::stale());
        }
        self.session.use_catalog(catalog).await?;
        if let Some(binding) = &self.schema {
            binding.epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.edit_slot().take();
        Ok(())
    }

    /// 拉取指定语句的下一批结果。
    pub async fn fetch(
        &self,
        query_id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        max_rows: u32,
    ) -> Result<ResultBatch> {
        let _guard = self.execution.lock().await;
        let result = self
            .session
            .fetch(query_id, statement_index, cursor, max_rows)
            .await;
        if let Err(error) = &result {
            self.observe_transaction_error(error);
        }
        if result.as_ref().is_ok_and(|batch| !batch.has_more) {
            self.release_edit_cursor(query_id);
        }
        result
    }

    /// 取消查询。**不**获取执行锁，必须能在执行进行中生效。
    pub async fn cancel(&self, query_id: &QueryId) -> Result<()> {
        self.session.cancel(query_id).await
    }

    /// 释放查询游标与相关资源。
    pub async fn close_query(&self, query_id: &QueryId) -> Result<()> {
        let _guard = self.execution.lock().await;
        let result = self.session.close_query(query_id).await;
        if result.is_ok()
            || result
                .as_ref()
                .is_err_and(|error| error.code() == ErrorCode::QUERY_NOT_FOUND)
        {
            self.release_edit_cursor(query_id);
        }
        result
    }

    fn edit_slot(&self) -> MutexGuard<'_, Option<QueryEdit>> {
        self.query_edit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn discard_edit_target(&self, id: &QueryId) {
        let mut slot = self.edit_slot();
        if slot.as_ref().is_some_and(|edit| edit.id == *id) {
            slot.take();
        }
    }

    fn release_edit_cursor(&self, id: &QueryId) {
        if let Some(edit) = self.edit_slot().as_mut().filter(|edit| edit.id == *id) {
            edit.released = true;
        }
    }

    /// Retrieve the original source proof. The write path checks it again under the execution lock.
    pub fn query_edit_target(
        &self,
        id: &QueryId,
        object: &ObjectRef,
        transaction: Option<&TransactionId>,
    ) -> Result<QueryEditTarget> {
        let epoch = self
            .table_action_epoch
            .try_read()
            .map_err(|_| table_action_busy())?;
        self.query_edit_at_epoch(id, object, transaction, *epoch)
    }

    fn query_edit_at_epoch(
        &self,
        id: &QueryId,
        object: &ObjectRef,
        transaction: Option<&TransactionId>,
        epoch: u64,
    ) -> Result<QueryEditTarget> {
        self.edit_slot()
            .as_ref()
            .filter(|edit| {
                edit.table_action_epoch == epoch
                    && edit.released
                    && edit.id == *id
                    && edit.target.object == *object
                    && edit.transaction.as_ref() == transaction
            })
            .map(|edit| edit.target.clone())
            .ok_or_else(|| {
                Error::failed_precondition(
                    ErrorCode::TABLE_DATA_READ_ONLY,
                    "The query target, transaction or cursor release could not be verified",
                )
            })
    }

    fn ensure_query_write(
        &self,
        source: Option<&QueryId>,
        guard: Option<&QueryWriteGuard>,
        object: &ObjectRef,
        transaction: Option<&TransactionId>,
        scope: (&Arc<RwLock<u64>>, u64),
        browse_proof: Option<&QueryId>,
    ) -> Result<()> {
        let (domain, epoch) = scope;
        if epoch == UNSETTLED_TABLE_ACTION {
            return Err(table_action_unsettled());
        }
        match (source, guard, browse_proof) {
            (None, None, None)
                if Arc::ptr_eq(domain, &self.table_action_epoch)
                    && self.legacy_edit_epoch == Some(epoch)
                    && !self
                        .table_data()
                        .is_some_and(TableDataProvider::requires_browse_edit_proof) =>
            {
                Ok(())
            }
            (None, None, Some(proof))
                if self
                    .browse_edit
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|read| {
                        Arc::ptr_eq(&read.domain, domain)
                            && read.epoch == epoch
                            && &read.object == object
                            && &read.proof == proof
                    }) =>
            {
                Ok(())
            }
            (Some(id), Some(guard), None)
                if Arc::ptr_eq(domain, &self.table_action_epoch)
                    && self.query_edit_at_epoch(id, object, transaction, epoch)?
                        == guard.target =>
            {
                Ok(())
            }
            _ => Err(Error::failed_precondition(
                ErrorCode::TABLE_DATA_READ_ONLY,
                "The edit proof is stale. Refresh the table or run the query again before editing",
            )),
        }
    }

    /// 元数据能力；不支持的驱动返回 `None`。
    #[must_use]
    pub fn metadata(&self) -> Option<&dyn MetadataProvider> {
        self.session.metadata()
    }

    /// 表数据浏览能力（ADR 0017）；不支持的驱动返回 `None`。
    ///
    /// 只是把能力透传给驱动，不在这里做分页或游标解析——游标归驱动所有。
    #[must_use]
    pub fn table_data(&self) -> Option<&dyn TableDataProvider> {
        self.session.table_data()
    }

    /// 在会话执行锁内浏览一页表数据（#69）。
    ///
    /// 浏览是驱动上的一条只读语句，但它与写入共用**同一条**物理连接（ADR 0008）：
    /// 不持锁时，一页查询会与并发的 DDL / 写批次在同一条连接上交错，游标可能读到
    /// 改动中的 schema，错误分类也会变得不可解释。因此这里与 `execute` /
    /// `apply_row_changes` 争用同一把执行锁。
    ///
    /// # 锁边界
    ///
    /// - 持锁范围只有「取能力 + 驱动 `browse`」这一条语句，结果映射在锁外；
    /// - 方法内部不调用任何会再次获取执行锁的入口，因此不存在同一把锁的重入等待；
    /// - 锁顺序不变：执行锁 →（必要时）事务登记锁，本方法不碰登记表。
    ///
    /// # Errors
    ///
    /// - 驱动未实现表数据浏览：`capability.unsupported`；
    /// - 驱动错误原样透传（游标非法、对象不存在等）。
    pub async fn browse(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<TablePage> {
        self.browse_locked(object, page, options, false)
            .await
            .map(|(page, _)| page)
    }

    /// Returns the page and, when writable, the proof bound to this exact result.
    pub async fn browse_with_edit_proof(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<(TablePage, Option<QueryId>)> {
        self.browse_locked(object, page, options, true).await
    }

    async fn browse_locked(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
        request_proof: bool,
    ) -> Result<(TablePage, Option<QueryId>)> {
        let _guard = self.execution.lock().await;
        let (domain, _) = self.target_action_epoch(object).await?;
        let epoch = domain.try_read().map_err(|_| table_action_busy())?;
        let provider = self.table_data_provider()?;
        let (mut result, target) = if request_proof {
            provider
                .browse_with_edit_target(object, page, options)
                .await?
        } else {
            (provider.browse(object, page, options).await?, None)
        };
        let snapshot = target.and_then(|target| BrowseWriteSnapshot::new(target, &result.rows));
        let proof = if *epoch == UNSETTLED_TABLE_ACTION {
            result.read_only = true;
            result.read_only_reason = None;
            None
        } else if result.read_only || !request_proof {
            None
        } else if provider.requires_browse_edit_target() && snapshot.is_none() {
            result.read_only = true;
            result.read_only_reason = None;
            None
        } else {
            let proof = QueryId::new();
            self.retain_editor_scope(proof, object, None, false).await;
            *self
                .browse_edit
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(BrowseEdit {
                domain: Arc::clone(&domain),
                proof,
                epoch: *epoch,
                object: object.clone(),
                snapshot,
            });
            Some(proof)
        };
        if proof.is_none() {
            let mut prior_browse = self
                .browse_edit
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if prior_browse
                .as_ref()
                .is_some_and(|read| &read.object == object)
            {
                prior_browse.take();
            }
        }
        Ok((result, proof))
    }

    /// 在会话执行锁内列出元数据子节点（#69）。
    ///
    /// 与 [`SessionHandle::browse`] 同理：元数据查询也走同一条连接，必须串行。
    ///
    /// # Errors
    ///
    /// - 驱动未实现元数据浏览：`capability.unsupported`；
    /// - 驱动错误原样透传（页 token 非法、父节点不存在等）。
    pub async fn list_children(
        &self,
        parent: Option<ObjectRef>,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_checked(parent, None, page, false).await
    }

    /// 在会话执行锁内按过滤条件列出元数据子节点（`ListNodes.filter`，#82）。
    ///
    /// 与 [`SessionHandle::list_children`] 共用同一条物理连接与执行锁：过滤是下推到
    /// 数据库的查询，不是内存筛选（ADR 0019）。驱动未实现下推时原样返回
    /// `capability.unsupported`——服务端不得静默丢掉过滤条件。
    ///
    /// # Errors
    ///
    /// - 驱动未实现过滤下推：`capability.unsupported`；
    /// - 过滤条件非法：`metadata.filter_invalid`；
    /// - 驱动错误原样透传（页 token 非法、父节点不存在、无权限等）。
    pub async fn list_children_filtered(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_checked(parent, Some(filter), page, false)
            .await
    }

    /// List metadata with an optional filter and optionally require a session without a transaction.
    pub async fn list_children_checked(
        &self,
        parent: Option<ObjectRef>,
        filter: Option<&ObjectFilter>,
        page: &PageRequest,
        require_no_transaction: bool,
    ) -> Result<Page<ObjectNode>> {
        let _guard = self.lock_for_metadata(require_no_transaction).await?;
        let provider = self.metadata_provider()?;
        match filter {
            Some(filter) => provider.list_children_filtered(parent, filter, page).await,
            None => provider.list_children(parent, page).await,
        }
    }

    /// List one metadata page with the caller's cancellation identity.
    pub async fn list_children_for_read(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
        read: &MetadataRead,
    ) -> Result<Page<ObjectNode>> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .list_children_for_read(parent, filter, page, read)
            .await
    }

    /// Read a child page and its supported batch properties under the session lock.
    ///
    /// # Errors
    ///
    /// Returns the driver's listing or batch metadata error.
    pub async fn list_children_with_metadata(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
        require_no_transaction: bool,
    ) -> Result<ObjectListPage> {
        let _guard = self.lock_for_metadata(require_no_transaction).await?;
        self.metadata_provider()?
            .list_children_with_metadata(parent, filter, page)
            .await
    }

    /// 在会话执行锁内读取列的元数据（#69）。
    ///
    /// # Errors
    ///
    /// - 驱动未实现元数据浏览：`capability.unsupported`；
    /// - 驱动错误原样透传（对象不存在、无权限等）。
    pub async fn columns(
        &self,
        object: &ObjectRef,
        require_no_transaction: bool,
    ) -> Result<Vec<ColumnMeta>> {
        let _guard = self.lock_for_metadata(require_no_transaction).await?;
        self.metadata_provider()?.columns(object).await
    }

    // Keep the transaction check and metadata dispatch under the same execution lock.
    async fn lock_for_metadata(
        &self,
        require_no_transaction: bool,
    ) -> Result<ExecutionGuard<'_, ()>> {
        let guard = self.execution.lock().await;
        if require_no_transaction
            && self.session.session_context().await?.transaction_open != Some(false)
        {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "Metadata requires a physical session confirmed to be outside a transaction",
            ));
        }
        Ok(guard)
    }

    /// 在会话执行锁内读取对象的 DDL（`GetDdl`，#83）。
    ///
    /// DDL 读取在 SQLite 上是 `sqlite_master` 查询、在 MariaDB 上是 `SHOW CREATE ...`：
    /// 两者都是**下发到同一条物理连接的语句**，与执行、浏览、写批次争用同一把执行锁
    /// （ADR 0008 的路径表已列入）。不持锁时，一条并发的 `ALTER TABLE` 会让 DDL 读到
    /// 「改到一半的 schema」，返回的文本既不是旧结构也不是新结构。
    ///
    /// # Errors
    ///
    /// - 驱动未实现元数据浏览：`capability.unsupported`；
    /// - 驱动错误原样透传（对象不存在、种类不适用、无权限等）。
    pub async fn ddl(&self, object: &ObjectRef) -> Result<Ddl> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?.ddl(object).await
    }

    /// Read the DDL definition with the caller's cancellation identity.
    pub async fn ddl_for_read(&self, object: &ObjectRef, read: &MetadataRead) -> Result<Ddl> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?.ddl_for_read(object, read).await
    }

    /// Return the physical session's read-only plan format.
    #[must_use]
    pub fn explain_format(&self) -> Option<sqarvo_driver_api::driver::ExplainFormat> {
        self.session.explain_format()
    }

    /// Read a bounded table catalog page.
    pub async fn schema_objects(
        &self,
        catalog: &ObjectRef,
        page: &sqarvo_driver_api::metadata::SchemaObjectPage,
        read: &MetadataRead,
    ) -> Result<Vec<ObjectNode>> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .schema_objects(catalog, page, read)
            .await
    }

    /// Read ordered index key parts.
    pub async fn index_details(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<IndexDetail>> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?.index_details(object, read).await
    }

    /// Read existing engine statistics without collecting new statistics.
    pub async fn table_statistics(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableStatistics> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .table_statistics(object, read)
            .await
    }

    /// Read database-native DDL for a table-like object.
    pub async fn native_table_ddl(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<NativeTableDdl> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .native_table_ddl(object, read)
            .await
    }

    /// Read columns and optional table-definition attributes.
    pub async fn describe_columns(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<DescribedColumn>> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .describe_columns(object, read)
            .await
    }

    /// Read declared constraints and describe any coverage gaps.
    pub async fn table_constraints(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableConstraints> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .table_constraints(object, read)
            .await
    }

    /// Read a primary key under the registered metadata query ID.
    pub async fn primary_key_for_read(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<PrimaryKey> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?
            .primary_key_for_read(object, read)
            .await
    }

    /// Read declared foreign keys under the session execution lock.
    pub async fn foreign_keys(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<sqarvo_driver_api::metadata::ForeignKey>> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?.foreign_keys(object, read).await
    }

    /// 在会话执行锁内读取主键定义（`GetPrimaryKey`，#69）。
    ///
    /// # Errors
    ///
    /// - 驱动未实现元数据浏览：`capability.unsupported`；
    /// - 驱动错误原样透传（对象不存在、无权限等）。
    pub async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        let _guard = self.execution.lock().await;
        self.metadata_provider()?.primary_key(object).await
    }

    /// 在会话执行锁内读取行编辑用的主键定义（#69）。
    ///
    /// 与 [`SessionHandle::primary_key`] 读同一份数据库元数据，但走**表数据**能力
    /// （`TableDataProvider::primary_key`）：`ApplyRowChanges` 的能力前提是
    /// 「能改行」，不是「能浏览元数据」，不能因为驱动没实现元数据域就让写批次失败。
    ///
    /// # Errors
    ///
    /// - 驱动未实现表数据：`capability.unsupported`；
    /// - 驱动错误原样透传（对象不存在、无权限等）。
    pub async fn table_primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        let _guard = self.execution.lock().await;
        self.table_data_provider()?.primary_key(object).await
    }

    /// 取元数据能力；未实现时返回 `capability.unsupported`（不伪装成空列表）。
    fn metadata_provider(&self) -> Result<&dyn MetadataProvider> {
        self.session.metadata().ok_or_else(|| {
            Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement metadata browsing",
            )
        })
    }

    /// 取表数据能力；未实现时返回 `capability.unsupported`（不伪装成空页）。
    fn table_data_provider(&self) -> Result<&dyn TableDataProvider> {
        self.session.table_data().ok_or_else(|| {
            Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement table data browsing",
            )
        })
    }

    /// 开始显式事务（ADR 0017 §3）。
    ///
    /// 顺序固定：能力校验 → 执行锁（与在途语句串行）→ 查重 → 调驱动 → 登记。
    /// 同一会话最多一个打开事务，重复 `Begin` 返回 `transaction.already_active`。
    ///
    /// # Errors
    ///
    /// - 驱动未声明事务能力：`capability.unsupported`；
    /// - 会话已有打开事务：`transaction.already_active`；
    /// - 驱动拒绝（例如隔离级别不支持）：原样透传驱动的错误码。
    pub async fn begin_transaction(
        &self,
        options: TransactionOptions,
    ) -> Result<TransactionStatus> {
        if !self.supports_transactions() {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not declare transaction support. Explicit transactions are unavailable and will not fall back to autocommit",
            ));
        }

        // 执行锁：BEGIN 不能与在途语句交错，否则事务边界会被语句跨越（ADR 0008）。
        let _guard = self.execution.lock().await;

        // 查重是短临界区：标准库锁必须在 `.await` 之前释放。
        {
            let slot = lock_transactions(&self.transaction);
            if let Some(open) = slot.as_ref() {
                return Err(Error::already_exists(
                    ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                    format!(
                        "This session already has open transaction {}. Commit or roll it back first",
                        open.id()
                    ),
                ));
            }
        }

        let id = self.session.begin_transaction(options).await?;
        let transaction = Transaction::begin_with_id(id, options.isolation, options.read_only);
        let status = TransactionStatus::of(&transaction);
        *lock_transactions(&self.transaction) = Some(transaction);
        tracing::debug!(
            transaction = %id,
            isolation = ?options.isolation,
            read_only = options.read_only,
            "Explicit transaction started"
        );
        Ok(status)
    }

    /// 提交事务。
    ///
    /// 幂等：事务不存在、已结束，或 ID 不属于当前打开的事务时返回成功（ADR 0017 §3）。
    /// 失败态返回 `transaction.failed`，绝不当成空事务提交。
    ///
    /// # Errors
    ///
    /// - 事务处于失败态：`transaction.failed`；
    /// - 驱动提交失败：透传驱动错误（登记保留，可重试或改为回滚）。
    pub async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        // 执行锁：提交不能与在途语句并发，否则会提交到一半的语句。
        let _guard = self.execution.lock().await;

        {
            // Keep the transaction registered during validation and native commit.
            // A concurrent rollback routes here and waits for the execution lock.
            let slot = lock_transactions(&self.transaction);
            let Some(open) = slot.as_ref().filter(|open| open.id() == *transaction_id) else {
                tracing::debug!(
                    transaction = %transaction_id,
                    "The transaction does not exist or has ended. Returning success for idempotent commit"
                );
                return Ok(());
            };
            open.ensure_committable()?;
        }

        match self.session.commit_transaction(transaction_id).await {
            Ok(()) => {
                // 原生提交确认后才移除登记。重试会走已结束事务的幂等路径。
                if let Some(open) = self.take_transaction(transaction_id) {
                    let _ = open.commit();
                }
                tracing::debug!(transaction = %transaction_id, "Transaction committed");
                Ok(())
            }
            Err(error) => {
                // 驱动没能提交：事务可能仍在（可重试），也可能已被数据库中止。
                self.observe_transaction_error(&error);
                Err(error)
            }
        }
    }

    /// Enqueue commit on a disposable writable session and return its acknowledgement.
    /// If the acknowledgement is lost, close the session without replaying the commit.
    pub fn dispatch_commit(
        &self,
        transaction: TransactionId,
    ) -> Result<impl Future<Output = Result<()>> + Send + '_> {
        let guard = self.try_lock_dispatch()?;
        self.ensure_writable_transaction(Some(&transaction))?;
        let reply = self.session.dispatch_commit(transaction)?;
        Ok(async move {
            let _guard = guard;
            let result = reply.await;
            match &result {
                Ok(()) => {
                    let _ = self.take_transaction(&transaction);
                }
                Err(error) => self.observe_transaction_error(error),
            }
            result
        })
    }

    /// 回滚事务。
    ///
    /// 幂等：事务不存在、已结束，或 ID 不属于当前打开的事务时返回成功（ADR 0017 §3）。
    /// 失败态允许回滚。
    ///
    /// # Errors
    ///
    /// 驱动回滚失败时透传错误；登记按失败态保留（`Commit` 随后会被拒绝），
    /// 会话关闭时由强制回滚兜底。
    pub async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.rollback_transaction_inner(transaction_id, false).await
    }

    /// Roll back a disposable transaction and preserve an unconfirmed server result.
    pub async fn rollback_isolated_transaction(
        &self,
        transaction_id: &TransactionId,
    ) -> Result<()> {
        self.rollback_transaction_inner(transaction_id, true).await
    }

    async fn rollback_transaction_inner(
        &self,
        transaction_id: &TransactionId,
        isolated: bool,
    ) -> Result<()> {
        let _guard = self.execution.lock().await;

        // Keep the registration visible while awaiting the database. A concurrent
        // RPC must find this session and wait for its execution lock.
        if self
            .transaction_status()
            .is_none_or(|open| open.transaction_id != *transaction_id)
        {
            tracing::debug!(
                transaction = %transaction_id,
                "The transaction does not exist or has ended. Returning success for idempotent rollback"
            );
            return Ok(());
        }

        let result = if isolated {
            self.session
                .rollback_isolated_transaction(transaction_id)
                .await
        } else {
            self.session.rollback_transaction(transaction_id).await
        };
        match result {
            Ok(()) => {
                if let Some(open) = self.take_transaction(transaction_id) {
                    let _ = open.rollback();
                }
                tracing::debug!(transaction = %transaction_id, "Transaction rolled back");
                Ok(())
            }
            Err(error) => {
                // 回滚失败时事务状态未知：按失败态保留登记，绝不当成已清理。
                if let Some(open) = lock_transactions(&self.transaction).as_mut() {
                    open.mark_failed();
                }
                Err(error)
            }
        }
    }

    /// 在会话执行锁内提交一批行变更（#61），取消走独立令牌（#70）。
    ///
    /// 把「校验事务登记 → 调驱动写批次 → 观察事务失败态」放在**同一把**会话执行锁
    /// 内（ADR 0008）：如果先校验再释放锁，并发的 `Commit` / `Rollback` 可以在校验
    /// 与驱动调用之间结束事务，批次就会写进已结束的事务（或以自动提交落库），
    /// 而调用方以为自己仍在原事务里。串行化后只有两种合法结果：
    ///
    /// - 批次先拿到锁：写入属于当前事务，随后的 `Commit` / `Rollback` 决定去留；
    /// - 事务结束先拿到锁：登记已移除，本方法返回 `transaction.not_found`，一个字节都不写。
    ///
    /// # 取消（ADR 0018）
    ///
    /// `cancel` 是取消令牌。取消方（`CancelRowChanges`）只把令牌置位，**绝不获取**
    /// 这把执行锁——否则「取消一个正在跑的批次」会排在本方法后面等到批次自己结束，
    /// 取消永远不生效（死锁）。驱动在行与行之间读令牌，命中后整批回滚：
    ///
    /// - 自动提交模式：整批 `ROLLBACK`，库里不留半批；
    /// - 事务模式：回滚到本批 savepoint，外层事务仍可用（可继续写、可提交或回滚）。
    ///
    /// # 锁边界
    ///
    /// - 全程只持有会话执行锁（`tokio::sync::Mutex`），持有范围内只 await 驱动写入；
    /// - 事务登记是标准库互斥锁的短临界区，快照拷出后立即释放，**不跨 `.await`**
    ///   （AGENTS.md §11）；
    /// - 方法内部不调用任何会再次获取执行锁的入口（`execute` / `fetch` /
    ///   `begin_transaction` / `commit_transaction` / `rollback_transaction`），
    ///   因此不存在同一把锁的重入等待；
    /// - 锁顺序固定为「执行锁 → 事务登记锁」，与 #44 的 `begin` / `commit` / `rollback`
    ///   一致，没有反向取锁路径。
    ///
    /// # Errors
    ///
    /// - 指定事务不存在、已结束或不属于当前会话：`transaction.not_found`；
    /// - 事务已失败：`transaction.failed`；
    /// - 只读事务：`table_data.read_only`；
    /// - 未指定事务但会话已有打开事务：`transaction.already_active`；
    /// - 驱动未实现行编辑：`capability.unsupported`；
    /// - 驱动执行错误：原样透传（事务被数据库中止时同时把登记切到失败态）。
    pub async fn apply_row_changes(
        &self,
        requested_transaction: Option<&TransactionId>,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<RowChangeReport> {
        self.apply_row_changes_from_query(requested_transaction, request, cancel, None, None)
            .await
            .map(|(report, _, _)| report)
    }

    /// Check an optional query source under the same execution lock as the write.
    pub async fn apply_row_changes_from_query(
        &self,
        requested_transaction: Option<&TransactionId>,
        mut request: RowChangeRequest,
        cancel: &RowChangeCancel,
        source: Option<&QueryId>,
        browse_proof: Option<&QueryId>,
    ) -> Result<(RowChangeReport, Option<QueryId>, Vec<(usize, Row)>)> {
        let _guard = self.execution.lock().await;

        // 校验与写入必须同处一把锁：登记快照在 `.await` 前拷出，锁本身已释放。
        self.ensure_writable_transaction(requested_transaction)?;
        let (domain, _) = self.target_action_epoch(&request.object).await?;
        let epoch = domain.try_read().map_err(|_| table_action_busy())?;
        self.ensure_query_write(
            source,
            request.query_guard.as_ref(),
            &request.object,
            requested_transaction,
            (&domain, *epoch),
            browse_proof,
        )?;

        let provider = self.session.table_data().ok_or_else(|| {
            Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row editing",
            )
        })?;
        if !provider.supports_row_edits() {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row editing",
            ));
        }

        let object = request.object.clone();
        let result = if source.is_none() && provider.requires_browse_edit_target() {
            let (guard, positions) = self
                .browse_edit
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .filter(|read| Some(&read.proof) == browse_proof)
                .and_then(|read| read.snapshot.as_ref())
                .ok_or_else(browse_values_unavailable)?
                .guard(request.effective_changes())?;
            request.query_guard = Some(guard);
            provider
                .apply_browse_row_changes(request, cancel)
                .await
                .map(|(report, rows)| {
                    let mut refreshed = Vec::new();
                    if let Some(browse) = self
                        .browse_edit
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_mut()
                        .filter(|read| Some(&read.proof) == browse_proof)
                        && let Some(snapshot) = browse.snapshot.as_mut()
                        && report.results.iter().any(|row| row.outcome.is_applied())
                    {
                        refreshed = snapshot.renew(&positions, &report, rows);
                    }
                    (report, refreshed)
                })
        } else if source.is_none() {
            provider
                .apply_browse_row_changes(request, cancel)
                .await
                .map(|(report, rows)| {
                    let refreshed = report
                        .results
                        .iter()
                        .zip(rows)
                        .filter(|(result, _)| result.outcome.is_applied())
                        .filter_map(|(result, row)| row.map(|row| (result.index, row)))
                        .collect();
                    (report, refreshed)
                })
        } else {
            provider
                .apply_row_changes(request, cancel)
                .await
                .map(|report| (report, Vec::new()))
        };
        let result = result.map(|(report, refreshed)| {
            let mut next = None;
            if let Some(proof) = browse_proof
                && (provider.requires_browse_edit_target() || provider.requires_browse_edit_proof())
                && report.results.iter().any(|row| row.outcome.is_applied())
                && let Some(browse) = self
                    .browse_edit
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_mut()
                    .filter(|read| &read.proof == proof)
            {
                // A late request must not reuse this proof after a row changes keys.
                browse.proof = QueryId::new();
                next = Some(browse.proof);
            }
            (report, next, refreshed)
        });
        if let Ok((_, Some(proof), _)) = &result {
            self.retain_editor_scope(*proof, &object, None, false).await;
        }
        if let Err(error) = &result {
            // 驱动可能已经中止了事务（SQLite 自动回滚、MariaDB 事务丢失）：
            // 在执行锁内把登记切到失败态，后续 Commit 不得再问驱动。
            self.observe_transaction_error(error);
        }
        result
    }

    /// 在会话执行锁内插入一批新行（v0.2.2，#85）。
    ///
    /// 与 [`SessionHandle::apply_row_changes`] 同一信封：事务登记校验、驱动写入、
    /// 「事务被数据库中止」的观察全部在同一把会话执行锁内完成（ADR 0008）。
    /// 如果先校验再放锁，并发的 `Commit` / `Rollback` 能在校验与驱动调用之间结束
    /// 事务，插入就会写进已结束的事务（或退化成自动提交）。
    ///
    /// # Errors
    ///
    /// - 指定事务不存在、已结束或不属于当前会话：`transaction.not_found`；
    /// - 事务已失败：`transaction.failed`；只读事务：`table_data.read_only`；
    /// - 未指定事务但会话已有打开事务：`transaction.already_active`；
    /// - 驱动未声明插入能力：`capability.unsupported`（绝不静默「插入 0 行」）；
    /// - 驱动执行错误：原样透传。
    pub async fn insert_rows(
        &self,
        requested_transaction: Option<&TransactionId>,
        request: InsertRowsRequest,
    ) -> Result<InsertReport> {
        self.insert_rows_from_query(requested_transaction, request, None, None)
            .await
    }

    /// Check an optional query source under the same execution lock as the write.
    pub async fn insert_rows_from_query(
        &self,
        requested_transaction: Option<&TransactionId>,
        request: InsertRowsRequest,
        source: Option<&QueryId>,
        browse_proof: Option<&QueryId>,
    ) -> Result<InsertReport> {
        let _guard = self.execution.lock().await;

        self.ensure_writable_transaction(requested_transaction)?;
        let (domain, _) = self.target_action_epoch(&request.object).await?;
        let epoch = domain.try_read().map_err(|_| table_action_busy())?;
        self.ensure_query_write(
            source,
            request.query_guard.as_ref(),
            &request.object,
            requested_transaction,
            (&domain, *epoch),
            browse_proof,
        )?;

        let provider = self.session.table_data().ok_or_else(|| {
            Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row editing",
            )
        })?;
        if !provider.supports_row_insertion() {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row insertion, which requires parameterized INSERT and a returned primary key",
            ));
        }

        let result = provider.insert_rows(request).await;
        if let Err(error) = &result {
            // 驱动可能已经把事务中止（死锁 / 连接丢失）：在执行锁内切到失败态。
            self.observe_transaction_error(error);
        }
        result
    }

    /// 校验行变更与事务的关系（ADR 0017 §3），返回领域错误。
    ///
    /// 只在调用方持有执行锁时使用：`open` 是登记快照，校验通过后到驱动调用之间
    /// 没有 `Commit` / `Rollback` 能插进来。
    fn ensure_writable_transaction(&self, requested: Option<&TransactionId>) -> Result<()> {
        let open = lock_transactions(&self.transaction)
            .as_ref()
            .map(TransactionStatus::of);
        match (requested, open) {
            (Some(requested), Some(open)) if open.transaction_id != *requested => {
                Err(Error::not_found(
                    ErrorCode::TRANSACTION_NOT_FOUND,
                    "The transaction does not exist or has ended. Autocommit fallback is disabled",
                ))
            }
            (Some(_), None) => Err(Error::not_found(
                ErrorCode::TRANSACTION_NOT_FOUND,
                "The transaction does not exist or has ended. Autocommit fallback is disabled",
            )),
            (Some(_), Some(open)) if open.state != TransactionState::Active => {
                Err(Error::failed_precondition(
                    ErrorCode::TRANSACTION_FAILED,
                    "The transaction failed and can only be rolled back",
                ))
            }
            (Some(_), Some(open)) if open.read_only => Err(Error::failed_precondition(
                ErrorCode::TABLE_DATA_READ_ONLY,
                "The current session has a read-only transaction and cannot apply row changes. Roll back the transaction first",
            )),
            (None, Some(_)) => Err(Error::already_exists(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "This session has an open transaction. Specify transaction_id when applying row changes. Autocommit fallback is disabled",
            )),
            _ => Ok(()),
        }
    }

    /// Abort this disposable session if the driver supports physical abort.
    pub async fn abort_isolated(&self) -> bool {
        self.session.abort_isolated().await
    }

    /// 关闭会话。
    pub async fn close(&self) -> Result<()> {
        self.session.close().await
    }

    /// 取出并移除指定事务的登记；ID 不匹配时不移动任何状态（幂等路径）。
    fn take_transaction(&self, transaction_id: &TransactionId) -> Option<Transaction> {
        let mut slot = lock_transactions(&self.transaction);
        let transaction = match slot.as_ref() {
            Some(open) if open.id() == *transaction_id => slot.take(),
            // 登记为空，或指向另一个事务：两种都是「没有可结束的事务」，不做任何改动。
            Some(_) | None => None,
        };
        drop(slot);
        if transaction.is_some() {
            // An edit proof can include keys read after a change that was later rolled back.
            self.browse_edit
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }
        transaction
    }

    /// 驱动报告事务已被数据库中止时，把登记切到失败态。
    fn observe_transaction_error(&self, error: &Error) {
        if !is_transaction_aborted(error) {
            return;
        }
        let mut slot = lock_transactions(&self.transaction);
        let Some(open) = slot.as_mut() else {
            return;
        };
        if open.state() != TransactionState::Failed {
            open.mark_failed();
            tracing::warn!(
                transaction = %open.id(),
                code = %error.code(),
                "The database aborted the transaction. Only rollback is allowed in the failed state"
            );
        }
    }
}

impl fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionHandle")
            .field("session_id", &self.summary.session_id)
            .field("display_name", &self.summary.display_name)
            .finish_non_exhaustive()
    }
}

/// 连接与会话管理器。
///
/// 持有驱动注册表与凭据存储：`credential_ref` → [`Secret`] 的解析由本类型负责
/// （ADR 0012 / 0015），gRPC 层不接触凭据存储，也不接触明文密码。
///
/// 事务归属（#44）：事务登记在**会话**上而不是管理器上，因此会话被移除时登记
/// 随之消失；管理器只负责在清理路径上强制回滚并计数。
pub struct SessionManager {
    registry: Arc<DriverRegistry>,
    credentials: Arc<dyn CredentialStore>,
    sessions: RwLock<HashMap<ConnectionId, Arc<Session>>>,
    cleanup: Arc<CleanupCounters>,
    closing: RwLock<()>,
    schema_slots: Arc<Semaphore>,
    table_action_domains: Arc<TableActionDomains>,
}

impl SessionManager {
    /// 由驱动注册表构造，凭据存储装配为 [`UnavailableCredentialStore`]。
    ///
    /// 带 `credential_ref` 的连接会得到 `credential.unavailable`，而不是悄悄以空密码
    /// 握手（ADR 0012「缺失时明确报错」）。生产装配用
    /// [`SessionManager::with_credential_store`]。
    #[must_use]
    pub fn new(registry: Arc<DriverRegistry>) -> Self {
        Self::with_credential_store(registry, Arc::new(UnavailableCredentialStore))
    }

    /// 由驱动注册表与凭据存储构造。
    ///
    /// 测试注入 [`MemoryCredentialStore`](sqarvo_local_store::MemoryCredentialStore)，
    /// 应用注入 [`open_default_credential_store`](sqarvo_local_store::open_default_credential_store)
    /// 的结果。
    #[must_use]
    pub fn with_credential_store(
        registry: Arc<DriverRegistry>,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        Self {
            registry,
            credentials,
            sessions: RwLock::new(HashMap::new()),
            cleanup: Arc::new(CleanupCounters::default()),
            closing: RwLock::new(()),
            schema_slots: Arc::new(Semaphore::new(8)),
            table_action_domains: Arc::default(),
        }
    }

    /// 测试连接。不创建长期会话。
    ///
    /// 未注册的驱动返回 `driver.not_found`，而不是伪造成功结果。
    /// `params.credential_ref` 存在时先解析为 [`Secret`] 再交给驱动；解析失败时不会
    /// 尝试连接数据库。
    pub async fn test_connection(&self, params: &ConnectionParams) -> Result<ConnectionTestReport> {
        params.validate()?;
        let driver = self.driver(&params.driver_id)?;
        // 明文只在这个块里存活，测试连接结束后立即丢弃。
        let report = {
            let secret = self.resolve_secret(params).await?;
            driver.test_connection(params, secret.as_ref()).await?
        };
        Ok(report)
    }

    /// 建立会话。
    ///
    /// 数据库握手在锁外完成，成功后才写入会话表。凭据解析同样在写会话表之前完成：
    /// 解析失败时既不会连库，也不会留下半死会话。
    pub async fn connect(
        &self,
        display_name: impl Into<String>,
        params: ConnectionParams,
    ) -> Result<SessionSummary> {
        let entry = self.open_session(display_name.into(), params, None).await?;
        Ok(self.publish_session(entry).await)
    }

    /// Open an ordinary session on the requested physical catalog of a verified profile.
    pub async fn connect_profile(
        &self,
        display_name: String,
        profile: ConnectionProfile,
        params: ConnectionParams,
    ) -> Result<SessionSummary> {
        let entry = self
            .open_profile_session(display_name, Arc::new(profile), params)
            .await?;
        Ok(self.publish_session(entry).await)
    }

    async fn open_profile_session(
        &self,
        display_name: String,
        profile: Arc<ConnectionProfile>,
        params: ConnectionParams,
    ) -> Result<Session> {
        if profile.params != params {
            let driver = self.driver(&profile.params.driver_id)?;
            let mut expected = profile.params.clone();
            expected.database.clone_from(&params.database);
            if !driver.catalog_requires_connection()
                || expected != params
                || params.database.as_deref().is_none_or(str::is_empty)
            {
                return Err(sqarvo_driver_api::schema::stale());
            }
        }
        let mut entry = self.open_session(display_name, params, None).await?;
        if entry.catalog_connection
            && let Some(target) = &entry.params.database
        {
            let context = entry.driver.session_context().await;
            if !matches!(&context, Ok(observed) if observed.default_catalog.as_deref() == Some(target.as_str()))
            {
                if let Err(error) = entry.driver.close().await {
                    self.cleanup
                        .cleanup_failures
                        .fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(code = %error.code(), "Could not close the unverified catalog session");
                }
                return Err(context
                    .err()
                    .unwrap_or_else(sqarvo_driver_api::schema::stale));
            }
        }
        entry.profile = Some(profile);
        Ok(entry)
    }

    /// Register a physical connection with its verified profile and structure purpose.
    pub async fn connect_schema(
        &self,
        display_name: String,
        profile: ConnectionProfile,
        params: ConnectionParams,
    ) -> Result<SessionSummary> {
        let entry = self.open_schema(display_name, profile, params).await?;
        Ok(self.publish_session(entry).await)
    }

    /// Open a profile-bound structure connection owned only by the caller.
    pub async fn connect_isolated_schema(
        &self,
        profile: ConnectionProfile,
    ) -> Result<SessionHandle> {
        let display_name = profile.name.clone();
        let params = profile.params.clone();
        Ok(self
            .open_schema(display_name, profile, params)
            .await?
            .handle())
    }

    async fn open_schema(
        &self,
        display_name: String,
        profile: ConnectionProfile,
        params: ConnectionParams,
    ) -> Result<Session> {
        let slot = Arc::clone(&self.schema_slots)
            .try_acquire_owned()
            .map_err(|_| {
                Error::resource_exhausted(
                    ErrorCode::SCHEMA_LIMIT,
                    "The structure session limit was reached",
                )
            })?;
        let profile = Arc::new(profile);
        let mut entry = self
            .open_profile_session(display_name, Arc::clone(&profile), params)
            .await?;
        entry.schema = Some(Arc::new(SchemaBinding {
            profile,
            epoch: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            _slot: slot,
        }));
        Ok(entry)
    }

    async fn publish_session(&self, entry: Session) -> SessionSummary {
        let summary = entry.summary.clone();
        self.sessions
            .write()
            .await
            .insert(summary.connection_id, Arc::new(entry));
        summary
    }

    /// Open a dedicated connection owned exclusively by the caller.
    ///
    /// The handle is not available through the shared session table. The owner must close
    /// it and resolve its transactions, including during shutdown.
    pub async fn connect_isolated(
        &self,
        display_name: impl Into<String>,
        params: ConnectionParams,
    ) -> Result<SessionHandle> {
        Ok(self
            .open_session(display_name.into(), params, None)
            .await?
            .handle())
    }

    /// Open an exclusive, disposable schema-management session.
    pub async fn connect_ddl(
        &self,
        display_name: impl Into<String>,
        params: ConnectionParams,
        preview: bool,
    ) -> Result<SessionHandle> {
        Ok(self
            .open_session(display_name.into(), params, Some(preview))
            .await?
            .handle())
    }

    async fn open_session(
        &self,
        display_name: String,
        params: ConnectionParams,
        ddl_preview: Option<bool>,
    ) -> Result<Session> {
        params.validate()?;
        if display_name.trim().is_empty() {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Session name cannot be empty",
            ));
        }

        let driver = self.driver(&params.driver_id)?;
        // 明文只在这个块里存活：握手一结束就丢弃，不会进入会话摘要或后续状态。
        let session = {
            let secret = self.resolve_secret(&params).await?;
            match ddl_preview {
                Some(preview) => {
                    driver
                        .connect_ddl(&params, secret.as_ref(), preview)
                        .await?
                }
                None => driver.connect(&params, secret.as_ref()).await?,
            }
        };
        let (table_action_epoch, table_action_scope_known) = self
            .table_action_domains
            .scope(session.table_action_domain().as_deref())?;
        let legacy_edit_epoch = table_action_epoch.try_read().ok().map(|epoch| *epoch);
        let mut capabilities = driver.descriptor().capabilities.names();
        if !table_action_scope_known {
            use sqarvo_driver_api::table_action::TableAction;
            capabilities.retain(|name| {
                ![
                    TableAction::Empty.capability(),
                    TableAction::Truncate.capability(),
                ]
                .contains(name)
            });
        }
        let summary = SessionSummary {
            connection_id: ConnectionId::new(),
            session_id: session.session_id(),
            driver_id: params.driver_id.clone(),
            display_name,
            capabilities,
            connected_at: OffsetDateTime::now_utc(),
            transaction: None,
        };

        Ok(Session {
            params: Arc::new(params),
            profile: None,
            catalog_connection: driver.catalog_requires_connection(),
            summary,
            driver: Arc::from(session),
            ddl: ddl_preview.is_some(),
            schema: None,
            execution: Arc::new(Mutex::new(())),
            query_edit: Arc::new(StdMutex::new(None)),
            table_action_epoch,
            table_action_domains: Arc::clone(&self.table_action_domains),
            table_action_scope_known,
            legacy_edit_epoch,
            browse_edit: Arc::default(),
            query_lifecycle: Arc::default(),
            disconnect_result: Mutex::new(None),
            transaction: Arc::new(StdMutex::new(None)),
        })
    }

    /// 断开并释放会话，返回被关闭会话的摘要。
    ///
    /// 清理期间禁止获取此会话，重复断连请求等待同一次驱动关闭。
    /// 只有在确认驱动关闭后才移除登记，关闭未确认时可由后续请求或退出清理接续。
    /// 清理路径**强制回滚**会话里打开的事务（ADR 0017 §3：断连由后端兜底，
    /// 不依赖前端发送 `Rollback`），失败的清理会留下 error 日志与计数。
    pub async fn disconnect(&self, connection_id: &ConnectionId) -> Result<SessionSummary> {
        let _closing = self.closing.read().await;
        let session = self.sessions.read().await.get(connection_id).cloned();
        let Some(session) = session else {
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                format!("Connection {connection_id} does not exist or is disconnected"),
            ));
        };
        let mut completed = session.disconnect_result.lock().await;
        if let Some(summary) = &*completed {
            return Ok(summary.clone());
        }
        session.query_lifecycle.disconnecting.cancel();
        let mut unconfirmed = UnconfirmedClose(Some(&self.cleanup.cleanup_failures));
        // 摘要先取：调用方需要知道「断开时关闭了什么事务」。
        let summary = session.snapshot();
        let _query = session.query_lifecycle.owner.lock().await;
        let _structure = lock_structure_close(&session).await;
        release_session(&session, &self.cleanup, "Disconnect").await;
        session.driver.close().await?;
        unconfirmed.0 = None;
        self.sessions.write().await.remove(connection_id);
        *completed = Some(summary.clone());
        Ok(summary)
    }

    /// 按驱动会话 ID 获取执行句柄。
    ///
    /// 句柄内部持有会话级执行锁，用于保证同一会话单条在途语句。
    pub async fn acquire(&self, session_id: &SessionId) -> Result<SessionHandle> {
        let handle = self.acquire_schema(session_id).await?;
        if handle.schema.is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::SCHEMA_BLOCKED,
                "This session only permits structure management",
            ));
        }
        Ok(handle)
    }

    /// Resolve a registered session for structure or connection lifecycle operations only.
    pub async fn acquire_schema(&self, session_id: &SessionId) -> Result<SessionHandle> {
        let sessions = self.sessions.read().await;
        sessions
            .values()
            .filter(|session| !session.query_lifecycle.disconnecting.is_cancelled())
            .find(|session| session.summary.session_id == *session_id)
            .map(|session| session.handle())
            .ok_or_else(|| {
                Error::not_found(
                    ErrorCode::SESSION_NOT_FOUND,
                    format!("Session {session_id} does not exist or is disconnected"),
                )
            })
    }

    /// 在指定会话上开始显式事务。
    ///
    /// 会话不存在是 `session.not_found`；能力与重复打开由 [`SessionHandle`] 判定。
    ///
    /// # Errors
    ///
    /// 见 [`SessionHandle::begin_transaction`]。
    pub async fn begin_transaction(
        &self,
        session_id: &SessionId,
        options: TransactionOptions,
    ) -> Result<TransactionStatus> {
        self.acquire(session_id)
            .await?
            .begin_transaction(options)
            .await
    }

    /// 提交事务。
    ///
    /// `TransactionRef` 只带事务 ID，因此实现是「反查持有该事务的会话」。
    /// 没有任何会话持有它时返回成功：重复提交、事务已结束、前端重试都必须无害
    /// （ADR 0017 §3）。真正的「事务必须存在」约束在写入路径上，不在本方法。
    ///
    /// # Errors
    ///
    /// 见 [`SessionHandle::commit_transaction`]。
    pub async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        if let Some(handle) = self.handle_holding(transaction_id).await {
            handle.commit_transaction(transaction_id).await
        } else {
            tracing::debug!(
                transaction = %transaction_id,
                "No session owns this transaction. Returning success for idempotent commit"
            );
            Ok(())
        }
    }

    /// 回滚事务。幂等语义与 [`SessionManager::commit_transaction`] 相同。
    ///
    /// # Errors
    ///
    /// 见 [`SessionHandle::rollback_transaction`]。
    pub async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        if let Some(handle) = self.handle_holding(transaction_id).await {
            handle.rollback_transaction(transaction_id).await
        } else {
            tracing::debug!(
                transaction = %transaction_id,
                "No session owns this transaction. Returning success for idempotent rollback"
            );
            Ok(())
        }
    }

    /// 所有活动会话，按建立时间排序（事务字段为读取时的快照）。
    pub async fn list(&self) -> Vec<SessionSummary> {
        let mut summaries: Vec<SessionSummary> = {
            let sessions = self.sessions.read().await;
            sessions
                .values()
                .filter(|session| !session.query_lifecycle.disconnecting.is_cancelled())
                .map(|session| session.snapshot())
                .collect()
        };
        summaries.sort_by_key(|summary| summary.connected_at);
        summaries
    }

    /// 活动会话数量。
    pub async fn active_count(&self) -> usize {
        self.sessions
            .read()
            .await
            .values()
            .filter(|session| !session.query_lifecycle.disconnecting.is_cancelled())
            .count()
    }

    /// 会话清理时成功强制回滚的事务数（进程内累计）。
    ///
    /// 与 [`SessionManager::cleanup_failure_count`] 一起构成清理路径的可观测计数：
    /// 两者都不包含用户显式 `Rollback` 的事务。
    #[must_use]
    pub fn forced_rollback_count(&self) -> u64 {
        self.cleanup.forced_rollbacks.load(Ordering::Relaxed)
    }

    /// 会话清理时未获确认的强制回滚或会话关闭次数（进程内累计）。
    ///
    /// 非零意味着无法确认进程已完整清理会话。
    #[must_use]
    pub fn cleanup_failure_count(&self) -> u64 {
        self.cleanup.cleanup_failures.load(Ordering::Relaxed)
    }

    /// 关闭全部会话，用于后端退出时清理。单个失败不影响其余会话。
    ///
    /// 每个会话的清理（强制回滚 + 关闭驱动）都在独立任务里进行：一个卡住的驱动
    /// 不会串行拖住其余会话的退出。驱动调用本身是异步的，清理路径不占用
    /// Tokio worker 做阻塞 I/O。
    pub async fn close_all(&self) {
        // Wait for in-progress Disconnect requests before taking over pending cleanup.
        let _closing = self.closing.write().await;
        let sessions: Vec<Arc<Session>> = {
            let mut guard = self.sessions.write().await;
            guard.drain().map(|(_, session)| session).collect()
        };
        let mut tasks = Vec::with_capacity(sessions.len());
        for session in sessions {
            session.query_lifecycle.disconnecting.cancel();
            let cleanup = Arc::clone(&self.cleanup);
            tasks.push(tokio::spawn(async move {
                let _query = session.query_lifecycle.owner.lock().await;
                let _structure = lock_structure_close(&session).await;
                release_session(&session, &cleanup, "Backend exiting").await;
                if let Err(error) = session.driver.close().await {
                    cleanup.cleanup_failures.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(session = %session.summary.session_id, code = %error.code(), "Failed to close the session");
                }
            }));
        }
        for task in tasks {
            if let Err(join_error) = task.await {
                self.cleanup
                    .cleanup_failures
                    .fetch_add(1, Ordering::Relaxed);
                // 清理任务 panic 不能吞掉：这会留下未回滚的事务。
                tracing::error!(
                    panicked = join_error.is_panic(),
                    "The session cleanup task ended unexpectedly"
                );
            }
        }
    }

    /// 反查持有指定事务的会话句柄；没有会话持有时返回 `None`。
    ///
    /// 只持有读锁构造句柄，随后立即释放：调用方要在锁外执行驱动的 `.await`。
    async fn handle_holding(&self, transaction_id: &TransactionId) -> Option<SessionHandle> {
        let sessions = self.sessions.read().await;
        sessions
            .values()
            .filter(|session| !session.query_lifecycle.disconnecting.is_cancelled())
            .find(|session| session.holds_transaction(transaction_id))
            .map(|session| session.handle())
    }

    /// 解析 `credential_ref` 为 [`Secret`]（ADR 0012 / 0015）。
    ///
    /// `CredentialStore` 是同步 trait：调用必须放进阻塞池，否则密钥环往返（D-Bus，
    /// 锁定时可能等了用户）会占住 Tokio worker。返回的 `Secret` 只在这个调用栈上存活，
    /// 不缓存、不进会话摘要、不写日志。
    ///
    /// 错误原样透传凭据存储的分类：引用不存在是 `credential.not_found`，
    /// 存储不可用/锁定/权限拒绝是 `credential.unavailable`；文案来自存储层，不含密码。
    async fn resolve_secret(&self, params: &ConnectionParams) -> Result<Option<Secret>> {
        let Some(reference) = params.credential_ref.as_deref() else {
            return Ok(None);
        };
        let store = Arc::clone(&self.credentials);
        let reference = reference.to_owned();
        let secret = tokio::task::spawn_blocking(move || store.get(&reference))
            .await
            .map_err(|join_error| {
                // JoinError 只带任务号与「panic / cancelled」，不含凭据内容；
                // 归到内部错误，避免上层把实现故障误判成认证失败。
                Error::internal(format!(
                    "The credential resolution task ended unexpectedly: {join_error}"
                ))
            })??;
        Ok(Some(secret))
    }

    fn driver(&self, id: &DriverId) -> Result<Arc<dyn sqarvo_driver_api::Driver>> {
        self.registry.get(id).ok_or_else(|| {
            Error::not_found(
                ErrorCode::DRIVER_NOT_FOUND,
                format!("Driver {id} is not registered and cannot establish a connection"),
            )
        })
    }
}

/// 会话释放路径的强制回滚：清空事务登记，并如实记录成功与失败。
///
/// 顺序与约束：
///
/// 1. 取走登记是标准库锁下的短临界区，**不跨 `.await`**；
/// 2. 实际回滚是驱动的异步调用（SQLite 在自己的执行线程上跑、MariaDB 走异步
///    连接池），因此本函数不阻塞 Tokio worker，也无须 `spawn_blocking`；
/// 3. 失败不能静默：写 error 日志并累加 `cleanup_failures`，由调用方继续关闭驱动
///    （驱动自身的关闭路径也会尝试回滚，但**不依赖**它——ADR 0017 §3 要求后端兜底）。
async fn release_session(session: &Session, cleanup: &CleanupCounters, reason: &str) {
    let open = {
        let mut slot = lock_transactions(&session.transaction);
        slot.take()
    };
    let Some(open) = open else {
        return;
    };
    let id = open.id();
    match session.driver.rollback_transaction(&id).await {
        Ok(()) => {
            cleanup.forced_rollbacks.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                transaction = %id,
                session = %session.summary.session_id,
                reason,
                "Session cleanup forced rollback of an open transaction"
            );
        }
        Err(error) => {
            cleanup.cleanup_failures.fetch_add(1, Ordering::Relaxed);
            tracing::error!(
                transaction = %id,
                session = %session.summary.session_id,
                reason,
                code = %error.code(),
                "Session cleanup could not roll back the open transaction. The transaction may still be open"
            );
        }
    }
}

/// 驱动报告的错误是否意味着「事务已被数据库中止」。
///
/// 覆盖两类真实信号：
///
/// - `transaction.failed`：两个内置驱动在事务被数据库回滚后使用的稳定错误码；
/// - `mariadb.transaction_lost`：MariaDB 连接断开时无法确认提交结果，驱动按丢失处理。
///   该码定义在 MariaDB 驱动内（`crates/drivers/mariadb/src/error.rs`），通用层不新增
///   通用码，只按它的字符串识别。
fn is_transaction_aborted(error: &Error) -> bool {
    let code = error.code();
    code == ErrorCode::TRANSACTION_FAILED
        || code == ErrorCode::from_static("mariadb.transaction_lost")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    use async_trait::async_trait;
    use sqarvo_common::{ErrorCategory, QueryId};
    use sqarvo_driver_api::{
        Capabilities, ConnectionTestReport, Driver, DriverDescriptor, DriverSession,
        ExecuteRequest, ExecutionStart, ResultBatch, TlsMode,
    };
    use sqarvo_local_store::MemoryCredentialStore;

    use super::*;

    struct TestDriver {
        descriptor: DriverDescriptor,
        fixed_catalog: Option<String>,
    }

    struct TestSession {
        id: SessionId,
        catalog: Option<String>,
    }

    #[async_trait]
    impl DriverSession for TestSession {
        fn session_id(&self) -> SessionId {
            self.id
        }

        async fn session_context(&self) -> Result<SessionContext> {
            Ok(SessionContext {
                default_catalog: self.catalog.clone(),
                catalog_kind: sqarvo_driver_api::driver::CatalogKind::Database,
                sql_mode: None,
                transaction_open: Some(false),
            })
        }

        async fn execute(&self, _request: ExecuteRequest) -> Result<ExecutionStart> {
            Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "test driver does not execute SQL",
            ))
        }

        async fn fetch(
            &self,
            _query_id: &QueryId,
            _statement_index: u32,
            _cursor: Option<&str>,
            _max_rows: u32,
        ) -> Result<ResultBatch> {
            Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "test driver does not fetch results",
            ))
        }

        async fn cancel(&self, _query_id: &QueryId) -> Result<()> {
            Ok(())
        }

        async fn close(&self) -> Result<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl Driver for TestDriver {
        fn descriptor(&self) -> &DriverDescriptor {
            &self.descriptor
        }

        fn catalog_requires_connection(&self) -> bool {
            self.fixed_catalog.is_some()
        }

        async fn test_connection(
            &self,
            _params: &ConnectionParams,
            _secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<ConnectionTestReport> {
            Ok(ConnectionTestReport {
                reachable: true,
                latency: Duration::from_millis(3),
                server_version: Some("test-1.0".to_owned()),
                warnings: Vec::new(),
            })
        }

        async fn connect(
            &self,
            _params: &ConnectionParams,
            _secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<Box<dyn DriverSession>> {
            Ok(Box::new(TestSession {
                id: SessionId::new(),
                catalog: self.fixed_catalog.clone(),
            }))
        }
    }

    fn registry_with_test_driver() -> Arc<DriverRegistry> {
        registry_with_driver(Arc::new(TestDriver {
            descriptor: descriptor(),
            fixed_catalog: None,
        }))
    }

    fn descriptor() -> DriverDescriptor {
        DriverDescriptor {
            id: DriverId::new("test").unwrap(),
            display_name: "测试驱动".to_owned(),
            version: "0.0.0-test".to_owned(),
            supported_databases: Vec::new(),
            capabilities: Capabilities {
                transactions: true,
                ..Capabilities::default()
            },
        }
    }

    fn registry_with_driver(driver: Arc<dyn Driver>) -> Arc<DriverRegistry> {
        let mut registry = DriverRegistry::new();
        registry.register(driver).unwrap();
        Arc::new(registry)
    }

    /// 记录型驱动：留下每次调用收到的 `secret`，用于断言解析结果。
    ///
    /// 记录的是测试夹具里的假密码，不是真实凭据。
    struct RecordingDriver {
        descriptor: DriverDescriptor,
        calls: StdMutex<Vec<Option<String>>>,
    }

    impl RecordingDriver {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                descriptor: descriptor(),
                calls: StdMutex::new(Vec::new()),
            })
        }

        fn record(&self, secret: Option<&sqarvo_driver_api::Secret>) {
            self.calls
                .lock()
                .expect("记录锁未中毒")
                .push(secret.map(|secret| secret.expose().to_owned()));
        }

        fn calls(&self) -> Vec<Option<String>> {
            self.calls.lock().expect("记录锁未中毒").clone()
        }
    }

    #[async_trait]
    impl Driver for RecordingDriver {
        fn descriptor(&self) -> &DriverDescriptor {
            &self.descriptor
        }

        async fn test_connection(
            &self,
            _params: &ConnectionParams,
            secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<ConnectionTestReport> {
            self.record(secret);
            Ok(ConnectionTestReport {
                reachable: true,
                latency: Duration::from_millis(1),
                server_version: None,
                warnings: Vec::new(),
            })
        }

        async fn connect(
            &self,
            _params: &ConnectionParams,
            secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<Box<dyn DriverSession>> {
            self.record(secret);
            Ok(Box::new(TestSession {
                id: SessionId::new(),
                catalog: None,
            }))
        }
    }

    fn params() -> ConnectionParams {
        ConnectionParams {
            driver_id: DriverId::new("test").unwrap(),
            host: "localhost".to_owned(),
            port: 5432,
            database: Some("app".to_owned()),
            username: Some("app".to_owned()),
            credential_ref: None,
            tls: TlsMode::Preferred,
            tls_server_name: None,
            properties: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn structure_catalog_override_verifies_endpoint_and_native_catalog() {
        let profile = ConnectionProfile {
            profile_id: *ConnectionId::new().as_uuid(),
            revision: 1,
            name: "test".to_owned(),
            params: params(),
            file_path: String::new(),
            display_name: None,
            last_used: None,
        };
        let mut target = profile.params.clone();
        target.database = Some("reports".to_owned());

        let legacy = SessionManager::new(registry_with_test_driver());
        let error = legacy
            .connect_schema(profile.name.clone(), profile.clone(), target.clone())
            .await
            .unwrap_err();
        assert_eq!(error.code(), sqarvo_driver_api::schema::stale().code());

        let registry = registry_with_driver(Arc::new(TestDriver {
            descriptor: descriptor(),
            fixed_catalog: target.database.clone(),
        }));
        let sessions = SessionManager::new(registry);
        let mut wrong_catalog = target.clone();
        wrong_catalog.database = Some("unavailable".to_owned());
        let mut wrong_endpoint = target.clone();
        wrong_endpoint.host = "unverified.example".to_owned();
        for invalid in [wrong_catalog, wrong_endpoint] {
            let error = sessions
                .connect_schema(profile.name.clone(), profile.clone(), invalid)
                .await
                .unwrap_err();
            assert_eq!(error.code(), sqarvo_driver_api::schema::stale().code());
            assert_eq!(sessions.active_count().await, 0);
        }
        let summary = sessions
            .connect_schema(profile.name.clone(), profile.clone(), target)
            .await
            .unwrap();
        let handle = sessions.acquire_schema(&summary.session_id).await.unwrap();
        assert_eq!(handle.schema_binding().unwrap().profile(), &profile);
        assert!(handle.matches_connection_target(&profile, "reports"));
        assert!(!handle.matches_connection_target(&profile, "unavailable"));
        assert_eq!(
            handle
                .session_context()
                .await
                .unwrap()
                .default_catalog
                .as_deref(),
            Some("reports"),
        );
        sessions.disconnect(&summary.connection_id).await.unwrap();
    }

    #[tokio::test]
    async fn physical_script_catalog_requires_the_exact_bound_profile() {
        let profile = ConnectionProfile {
            profile_id: *ConnectionId::new().as_uuid(),
            revision: 1,
            name: "test".to_owned(),
            params: params(),
            file_path: String::new(),
            display_name: None,
            last_used: None,
        };
        let mut target = profile.params.clone();
        target.database = Some("reports".to_owned());
        let sessions = SessionManager::new(registry_with_driver(Arc::new(TestDriver {
            descriptor: descriptor(),
            fixed_catalog: target.database.clone(),
        })));
        let another = ConnectionProfile {
            profile_id: *ConnectionId::new().as_uuid(),
            params: target.clone(),
            ..profile.clone()
        };
        let unbound = sessions.connect("unbound", target.clone()).await.unwrap();
        let handle = sessions.acquire(&unbound.session_id).await.unwrap();
        assert!(!handle.matches_connection_target(&another, "reports"));

        let bound = sessions
            .connect_profile("bound".into(), profile.clone(), target)
            .await
            .unwrap();
        let handle = sessions.acquire(&bound.session_id).await.unwrap();
        assert!(handle.schema_binding().is_none());
        assert!(handle.matches_connection_target(&profile, "reports"));
        assert!(!handle.matches_connection_target(&another, "reports"));
        let stale = ConnectionProfile {
            revision: 2,
            ..profile
        };
        assert!(!handle.matches_connection_target(&stale, "reports"));
        for summary in [unbound, bound] {
            sessions.disconnect(&summary.connection_id).await.unwrap();
        }
    }

    fn params_with_reference(reference: &str) -> ConnectionParams {
        ConnectionParams {
            credential_ref: Some(reference.to_owned()),
            ..params()
        }
    }

    #[tokio::test]
    async fn unregistered_driver_fails_explicitly() {
        let manager = SessionManager::new(Arc::new(DriverRegistry::new()));
        let error = manager.test_connection(&params()).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::DRIVER_NOT_FOUND);
        assert_eq!(manager.active_count().await, 0);
    }

    #[tokio::test]
    async fn connect_and_disconnect_roundtrip() {
        let manager = SessionManager::new(registry_with_test_driver());
        let summary = manager.connect("本地测试", params()).await.unwrap();
        assert_eq!(manager.active_count().await, 1);
        assert_eq!(summary.capabilities, ["transactions"]);
        assert_eq!(manager.list().await, vec![summary.clone()]);

        manager.disconnect(&summary.connection_id).await.unwrap();
        assert_eq!(manager.active_count().await, 0);

        let error = manager
            .disconnect(&summary.connection_id)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::SESSION_NOT_FOUND);
    }

    #[tokio::test]
    async fn empty_display_name_is_rejected() {
        let manager = SessionManager::new(registry_with_test_driver());
        let error = manager.connect("   ", params()).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::CONFIG_INVALID);
    }

    #[tokio::test]
    async fn acquire_returns_handle_and_rejects_unknown_session() {
        let manager = SessionManager::new(registry_with_test_driver());
        let summary = manager.connect("acquire", params()).await.unwrap();
        let handle = manager.acquire(&summary.session_id).await.unwrap();
        assert_eq!(handle.summary().session_id, summary.session_id);

        let error = manager.acquire(&SessionId::new()).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::SESSION_NOT_FOUND);
    }

    #[tokio::test]
    async fn execution_is_serialized_per_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSession {
            id: SessionId,
            active: AtomicUsize,
            max_active: AtomicUsize,
        }

        #[async_trait]
        impl DriverSession for CountingSession {
            fn session_id(&self) -> SessionId {
                self.id
            }

            async fn execute(&self, _request: ExecuteRequest) -> Result<ExecutionStart> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(active, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                Err(Error::unsupported(
                    ErrorCode::CAPABILITY_UNSUPPORTED,
                    "counting session",
                ))
            }

            async fn fetch(
                &self,
                _query_id: &QueryId,
                _statement_index: u32,
                _cursor: Option<&str>,
                _max_rows: u32,
            ) -> Result<ResultBatch> {
                Err(Error::unsupported(
                    ErrorCode::CAPABILITY_UNSUPPORTED,
                    "counting session",
                ))
            }

            async fn cancel(&self, _query_id: &QueryId) -> Result<()> {
                Ok(())
            }

            async fn close(&self) -> Result<()> {
                Ok(())
            }
        }

        let counting = Arc::new(CountingSession {
            id: SessionId::new(),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        });
        let summary = SessionSummary {
            connection_id: ConnectionId::new(),
            session_id: counting.id,
            driver_id: DriverId::new("test").unwrap(),
            display_name: "counting".to_owned(),
            capabilities: Vec::new(),
            connected_at: OffsetDateTime::now_utc(),
            transaction: None,
        };
        let handle = SessionHandle {
            params: Arc::new(params()),
            profile: None,
            catalog_connection: false,
            summary,
            session: Arc::clone(&counting) as Arc<dyn DriverSession>,
            ddl: false,
            schema: None,
            execution: Arc::new(Mutex::new(())),
            query_edit: Arc::new(StdMutex::new(None)),
            table_action_epoch: Arc::default(),
            table_action_domains: Arc::default(),
            table_action_scope_known: false,
            legacy_edit_epoch: Some(0),
            browse_edit: Arc::default(),
            query_lifecycle: Arc::default(),
            transaction: Arc::new(StdMutex::new(None)),
        };

        let request = || ExecuteRequest {
            query_id: QueryId::new(),
            sql: "SELECT 1".to_owned(),
            max_rows: None,
            timeout: None,
        };
        let (first, second) = tokio::join!(handle.execute(request()), handle.execute(request()));
        assert!(first.is_err());
        assert!(second.is_err());
        assert_eq!(counting.max_active.load(Ordering::SeqCst), 1);
    }

    // ---- 凭据解析（#23）----

    const REF: &str = "sqarvo:conn/3f9a1c4e-7b2d-4a6f-9c11-0d2b8e5a71f4";
    const STORED_SECRET: &str = "s3cr3t-from-memory-store";

    fn manager_with_memory_store() -> (SessionManager, Arc<RecordingDriver>) {
        let driver = RecordingDriver::new();
        let store = Arc::new(MemoryCredentialStore::new());
        store
            .set(REF, &Secret::new(STORED_SECRET))
            .expect("写入内存凭据存储");
        (
            SessionManager::with_credential_store(registry_with_driver(driver.clone()), store),
            driver,
        )
    }

    #[tokio::test]
    async fn credential_reference_is_resolved_for_test_connection() {
        let (manager, driver) = manager_with_memory_store();
        let report = manager
            .test_connection(&params_with_reference(REF))
            .await
            .expect("测试连接应成功");
        assert!(report.reachable);
        assert_eq!(driver.calls(), vec![Some(STORED_SECRET.to_owned())]);
    }

    #[tokio::test]
    async fn credential_reference_is_resolved_for_connect() {
        let (manager, driver) = manager_with_memory_store();
        let summary = manager
            .connect("带凭据", params_with_reference(REF))
            .await
            .expect("连接应成功");
        assert_eq!(driver.calls(), vec![Some(STORED_SECRET.to_owned())]);
        assert_eq!(manager.active_count().await, 1);

        // 明文只活在驱动调用栈上：会话摘要（会进 gRPC 响应与日志）不能带密码。
        let rendered = format!("{summary:?}");
        assert!(!rendered.contains(STORED_SECRET), "{rendered}");
    }

    #[tokio::test]
    async fn absent_reference_passes_none() {
        let (manager, driver) = manager_with_memory_store();
        manager.test_connection(&params()).await.unwrap();
        manager.connect("无引用", params()).await.unwrap();
        assert_eq!(driver.calls(), vec![None, None]);
    }

    #[tokio::test]
    async fn missing_reference_fails_before_driver_is_called() {
        let driver = RecordingDriver::new();
        let manager = SessionManager::with_credential_store(
            registry_with_driver(driver.clone()),
            Arc::new(MemoryCredentialStore::new()),
        );

        for error in [
            manager
                .connect("缺失", params_with_reference(REF))
                .await
                .unwrap_err(),
            manager
                .test_connection(&params_with_reference(REF))
                .await
                .unwrap_err(),
        ] {
            assert_eq!(error.code(), ErrorCode::CREDENTIAL_NOT_FOUND);
            assert_eq!(error.category(), ErrorCategory::NotFound);
        }
        assert!(
            driver.calls().is_empty(),
            "凭据缺失时不应尝试连接数据库，实际 {:?}",
            driver.calls()
        );
        assert_eq!(manager.active_count().await, 0);
    }

    #[tokio::test]
    async fn unavailable_store_reports_credential_unavailable() {
        // `SessionManager::new` 装配 UnavailableCredentialStore：不 panic、不静默用空密码。
        let driver = RecordingDriver::new();
        let manager = SessionManager::new(registry_with_driver(driver.clone()));

        let error = manager
            .connect("不可用", params_with_reference(REF))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::CREDENTIAL_UNAVAILABLE);
        assert_eq!(error.category(), ErrorCategory::Unavailable);
        assert_eq!(
            driver.calls(),
            Vec::<Option<String>>::new(),
            "凭据解析失败时不应调用驱动"
        );
    }

    #[tokio::test]
    async fn credential_store_is_called_from_the_blocking_pool() {
        /// 记录 `get` 所在线程：同步 trait 必须落在阻塞池里，不能占用 async worker。
        struct ThreadProbeStore {
            reference: String,
            caller: StdMutex<Option<std::thread::ThreadId>>,
        }

        impl CredentialStore for ThreadProbeStore {
            fn get(&self, reference: &str) -> Result<Secret> {
                *self.caller.lock().expect("锁未中毒") = Some(std::thread::current().id());
                if reference == self.reference {
                    Ok(Secret::new("probe-secret"))
                } else {
                    Err(Error::not_found(
                        ErrorCode::CREDENTIAL_NOT_FOUND,
                        "探测存储中没有该引用",
                    ))
                }
            }

            fn set(&self, _reference: &str, _secret: &Secret) -> Result<()> {
                Ok(())
            }

            fn delete(&self, _reference: &str) -> Result<()> {
                Ok(())
            }

            fn implementation(&self) -> &'static str {
                "thread-probe"
            }
        }

        let store = Arc::new(ThreadProbeStore {
            reference: REF.to_owned(),
            caller: StdMutex::new(None),
        });
        let driver = RecordingDriver::new();
        let manager = SessionManager::with_credential_store(
            registry_with_driver(driver.clone()),
            Arc::clone(&store) as Arc<dyn CredentialStore>,
        );

        manager
            .test_connection(&params_with_reference(REF))
            .await
            .expect("测试连接应成功");
        assert_eq!(driver.calls(), vec![Some("probe-secret".to_owned())]);

        let called_on = store
            .caller
            .lock()
            .expect("锁未中毒")
            .expect("store.get 应被调用");
        assert_ne!(
            called_on,
            std::thread::current().id(),
            "CredentialStore 必须经 spawn_blocking 调用，不能在 async worker 上直接执行"
        );
    }

    #[tokio::test]
    async fn malformed_reference_is_rejected_before_driver_is_called() {
        // 引用里带着主机名/端口——宁可在这里拒绝，也不要去连一个「引用看起来像连接串」的库。
        let driver = RecordingDriver::new();
        let manager = SessionManager::with_credential_store(
            registry_with_driver(driver.clone()),
            Arc::new(MemoryCredentialStore::new()),
        );

        let error = manager
            .test_connection(&params_with_reference("sqarvo:conn/db.example.com:3306"))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::CONFIG_INVALID);
        assert_eq!(error.category(), ErrorCategory::InvalidArgument);
        assert_eq!(
            driver.calls(),
            Vec::<Option<String>>::new(),
            "凭据解析失败时不应调用驱动"
        );
    }

    // ---- 事务接线（#44）----

    /// 事务能力假驱动：记录驱动侧调用，并可注入提交/回滚失败与「事务已中止」。
    ///
    /// 只记录调用序列与事务 ID，不记录 SQL 文本或参数值。
    #[derive(Default)]
    struct TransactionLedger {
        calls: StdMutex<Vec<String>>,
        commit_gate: StdMutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        fail_rollback: std::sync::atomic::AtomicBool,
        fail_commit: std::sync::atomic::AtomicBool,
        aborted: std::sync::atomic::AtomicBool,
    }

    impl TransactionLedger {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("锁未中毒").clone()
        }

        fn record(&self, call: impl Into<String>) {
            self.calls.lock().expect("锁未中毒").push(call.into());
        }
    }

    struct LedgerSession {
        id: SessionId,
        ledger: Arc<TransactionLedger>,
    }

    #[async_trait]
    impl DriverSession for LedgerSession {
        fn session_id(&self) -> SessionId {
            self.id
        }

        async fn execute(&self, _request: ExecuteRequest) -> Result<ExecutionStart> {
            if self.ledger.aborted.load(Ordering::SeqCst) {
                // 与真实驱动一致：事务被数据库中止后，执行语句直接报 transaction.failed。
                return Err(Error::failed_precondition(
                    ErrorCode::TRANSACTION_FAILED,
                    "The transaction failed and can only be rolled back",
                ));
            }
            Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "ledger 驱动不执行 SQL",
            ))
        }

        async fn fetch(
            &self,
            _query_id: &QueryId,
            _statement_index: u32,
            _cursor: Option<&str>,
            _max_rows: u32,
        ) -> Result<ResultBatch> {
            Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "ledger 驱动不拉取结果",
            ))
        }

        async fn cancel(&self, _query_id: &QueryId) -> Result<()> {
            Ok(())
        }

        async fn close(&self) -> Result<()> {
            self.ledger.record("close");
            Ok(())
        }

        async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
            let id = TransactionId::new();
            self.ledger.record(format!(
                "begin {:?} {}",
                options.isolation, options.read_only
            ));
            self.ledger.record(format!("txn {id}"));
            Ok(id)
        }

        async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
            self.ledger.record(format!("commit {transaction_id}"));
            let gate = self.ledger.commit_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.await.expect("test must release the commit gate");
            }
            if self.ledger.fail_commit.load(Ordering::SeqCst) {
                return Err(Error::failed_precondition(
                    ErrorCode::TRANSACTION_FAILED,
                    "提交失败",
                ));
            }
            Ok(())
        }

        async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
            self.ledger.record(format!("rollback {transaction_id}"));
            if self.ledger.fail_rollback.load(Ordering::SeqCst) {
                return Err(Error::internal("回滚失败"));
            }
            Ok(())
        }
    }

    struct LedgerDriver {
        descriptor: DriverDescriptor,
        ledger: Arc<TransactionLedger>,
    }

    #[async_trait]
    impl Driver for LedgerDriver {
        fn descriptor(&self) -> &DriverDescriptor {
            &self.descriptor
        }

        async fn test_connection(
            &self,
            _params: &ConnectionParams,
            _secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<ConnectionTestReport> {
            Ok(ConnectionTestReport {
                reachable: true,
                latency: Duration::from_millis(1),
                server_version: None,
                warnings: Vec::new(),
            })
        }

        async fn connect(
            &self,
            _params: &ConnectionParams,
            _secret: Option<&sqarvo_driver_api::Secret>,
        ) -> Result<Box<dyn DriverSession>> {
            Ok(Box::new(LedgerSession {
                id: SessionId::new(),
                ledger: Arc::clone(&self.ledger),
            }))
        }
    }

    fn ledger_manager(transactions: bool) -> (SessionManager, Arc<TransactionLedger>) {
        let ledger = Arc::new(TransactionLedger::default());
        let descriptor = DriverDescriptor {
            id: DriverId::new("ledger").unwrap(),
            display_name: "事务假驱动".to_owned(),
            version: "0.0.0-test".to_owned(),
            supported_databases: Vec::new(),
            capabilities: Capabilities {
                transactions,
                ..Capabilities::default()
            },
        };
        let registry = registry_with_driver(Arc::new(LedgerDriver {
            descriptor,
            ledger: Arc::clone(&ledger),
        }));
        (SessionManager::new(registry), ledger)
    }

    fn ledger_params() -> ConnectionParams {
        ConnectionParams {
            driver_id: DriverId::new("ledger").unwrap(),
            ..params()
        }
    }

    async fn connect_ledger(manager: &SessionManager) -> SessionHandle {
        let summary = manager.connect("事务会话", ledger_params()).await.unwrap();
        manager.acquire(&summary.session_id).await.unwrap()
    }

    #[tokio::test]
    async fn begin_commit_and_status_roundtrip() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;

        assert!(handle.supports_transactions());
        assert!(handle.transaction().is_none());

        let status = handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: true,
            })
            .await
            .expect("开始事务");
        assert_eq!(status.isolation, IsolationLevel::Serializable);
        assert!(status.read_only);
        assert_eq!(status.state, TransactionState::Active);

        // 会话状态里能读到当前事务（id / 隔离级别 / 只读 / 状态）。
        let listed = manager.list().await;
        assert_eq!(listed.len(), 1);
        let open = listed[0].transaction.expect("会话应带当前事务");
        assert_eq!(open, status);

        // 驱动确实被调用，且 ID 与登记一致（通用层采纳驱动签发的 ID）。
        assert_eq!(
            ledger.calls(),
            vec![
                format!("begin {:?} true", IsolationLevel::Serializable),
                format!("txn {}", status.transaction_id),
            ]
        );

        handle
            .commit_transaction(&status.transaction_id)
            .await
            .expect("提交");
        assert!(handle.transaction().is_none());
        assert!(manager.list().await[0].transaction.is_none());
        assert_eq!(
            ledger.calls().last(),
            Some(&format!("commit {}", status.transaction_id))
        );
    }

    #[tokio::test]
    async fn second_begin_reports_already_active() {
        let (manager, _ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let options = TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        };
        handle.begin_transaction(options).await.expect("第一次开始");

        let error = handle
            .begin_transaction(options)
            .await
            .expect_err("同一会话不得同时打开两个事务");
        assert_eq!(error.code(), ErrorCode::TRANSACTION_ALREADY_ACTIVE);
        assert_eq!(error.category(), ErrorCategory::AlreadyExists);
    }

    #[tokio::test]
    async fn driver_without_transactions_is_rejected_before_begin() {
        let (manager, ledger) = ledger_manager(false);
        let handle = connect_ledger(&manager).await;
        assert!(!handle.supports_transactions());

        let error = handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Unspecified,
                read_only: false,
            })
            .await
            .expect_err("不支持事务的驱动必须明确拒绝");
        assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        assert_eq!(error.category(), ErrorCategory::Unsupported);
        assert!(
            ledger.calls().is_empty(),
            "能力校验失败时不应调用驱动，实际 {:?}",
            ledger.calls()
        );
    }

    #[tokio::test]
    async fn repeated_commit_and_rollback_are_idempotent() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let options = TransactionOptions {
            isolation: IsolationLevel::Serializable,
            read_only: false,
        };

        let first = handle.begin_transaction(options).await.unwrap();
        handle
            .commit_transaction(&first.transaction_id)
            .await
            .unwrap();
        // 重复提交：登记已清空，按 ADR 0017 §3 返回成功，不再打驱动。
        handle
            .commit_transaction(&first.transaction_id)
            .await
            .unwrap();

        let second = handle.begin_transaction(options).await.unwrap();
        handle
            .rollback_transaction(&second.transaction_id)
            .await
            .unwrap();
        handle
            .rollback_transaction(&second.transaction_id)
            .await
            .unwrap();

        // 指向未知事务同样幂等（重复提交与「从未存在」都要无害）。
        let unknown = TransactionId::new();
        manager.commit_transaction(&unknown).await.unwrap();
        manager.rollback_transaction(&unknown).await.unwrap();

        let commits = ledger
            .calls()
            .iter()
            .filter(|call| call.starts_with("commit "))
            .count();
        assert_eq!(commits, 1, "重复提交不得再打驱动");
    }

    #[tokio::test]
    async fn aborted_transaction_rejects_commit_and_allows_rollback() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let status = handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: false,
            })
            .await
            .unwrap();

        // 驱动报告事务被数据库中止：执行语句返回 transaction.failed。
        ledger.aborted.store(true, Ordering::SeqCst);
        let execute_error = handle
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: "INSERT INTO t VALUES (1)".to_owned(),
                max_rows: None,
                timeout: None,
            })
            .await
            .expect_err("中止后执行必须失败");
        assert_eq!(execute_error.code(), ErrorCode::TRANSACTION_FAILED);

        // 状态机接管：Commit 被拒，且不再向驱动发 COMMIT。
        let error = handle
            .commit_transaction(&status.transaction_id)
            .await
            .expect_err("失败态下提交必须被拒绝");
        assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
        assert_eq!(error.category(), ErrorCategory::FailedPrecondition);
        assert!(
            !ledger
                .calls()
                .iter()
                .any(|call| call.starts_with("commit ")),
            "失败态下不得向驱动发 COMMIT，实际 {:?}",
            ledger.calls()
        );

        // 失败态必须可见（前端事务徽标）。
        assert_eq!(
            handle.transaction().map(|open| open.state),
            Some(TransactionState::Failed)
        );

        // 失败态允许回滚，回滚后登记清空。
        handle
            .rollback_transaction(&status.transaction_id)
            .await
            .expect("失败态必须允许回滚");
        assert!(handle.transaction().is_none());
        assert!(
            ledger
                .calls()
                .contains(&format!("rollback {}", status.transaction_id)),
            "回滚必须落到驱动，实际 {:?}",
            ledger.calls()
        );
    }

    #[tokio::test]
    async fn disconnect_forces_rollback_and_counts_it() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let second = manager.connect("第二个", ledger_params()).await.unwrap();
        let status = handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: false,
            })
            .await
            .unwrap();

        let first = handle.summary().connection_id;
        manager.disconnect(&first).await.unwrap();

        assert_eq!(manager.active_count().await, 1, "只断开了一个会话");
        assert_eq!(manager.forced_rollback_count(), 1);
        assert_eq!(manager.cleanup_failure_count(), 0);
        assert!(
            ledger
                .calls()
                .contains(&format!("rollback {}", status.transaction_id)),
            "断连必须由后端强制回滚，实际 {:?}",
            ledger.calls()
        );

        manager.disconnect(&second.connection_id).await.unwrap();
        assert_eq!(manager.forced_rollback_count(), 1, "没有事务的会话不计数");
    }

    #[tokio::test]
    async fn cleanup_failure_is_counted_not_silently_swallowed() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: false,
            })
            .await
            .unwrap();

        ledger.fail_rollback.store(true, Ordering::SeqCst);
        let connection_id = handle.summary().connection_id;
        manager.disconnect(&connection_id).await.unwrap();

        assert_eq!(manager.forced_rollback_count(), 0);
        assert_eq!(
            manager.cleanup_failure_count(),
            1,
            "回滚失败必须计数，不能当成已清理"
        );
        assert_eq!(manager.active_count().await, 0);
    }

    #[tokio::test]
    async fn close_all_forces_rollback_for_every_session() {
        let (manager, _ledger) = ledger_manager(true);
        for name in ["a", "b"] {
            let summary = manager.connect(name, ledger_params()).await.unwrap();
            let handle = manager.acquire(&summary.session_id).await.unwrap();
            handle
                .begin_transaction(TransactionOptions {
                    isolation: IsolationLevel::Serializable,
                    read_only: false,
                })
                .await
                .unwrap();
        }

        manager.close_all().await;
        assert_eq!(manager.active_count().await, 0);
        assert_eq!(manager.forced_rollback_count(), 2);
        assert_eq!(manager.cleanup_failure_count(), 0);
    }

    #[tokio::test]
    async fn begin_on_unknown_session_reports_session_not_found() {
        let (manager, _ledger) = ledger_manager(true);
        let error = manager
            .begin_transaction(
                &SessionId::new(),
                TransactionOptions {
                    isolation: IsolationLevel::Unspecified,
                    read_only: false,
                },
            )
            .await
            .expect_err("会话不存在必须报错");
        assert_eq!(error.code(), ErrorCode::SESSION_NOT_FOUND);
    }

    #[tokio::test]
    async fn completed_transaction_rejects_the_old_browse_write_proof() {
        let (manager, _) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let object = ObjectRef {
            session_id: handle.summary.session_id,
            kind: sqarvo_driver_api::ObjectKind::Table,
            qualified_name: sqarvo_driver_api::QualifiedName::new(None, None, "fixture"),
        };
        for commit in [false, true] {
            let status = handle
                .begin_transaction(TransactionOptions {
                    isolation: IsolationLevel::ReadCommitted,
                    read_only: false,
                })
                .await
                .unwrap();
            let proof = QueryId::new();
            let domain = &handle.table_action_epoch;
            *handle.browse_edit.lock().unwrap() = Some(BrowseEdit {
                domain: Arc::clone(domain),
                proof,
                epoch: 0,
                object: object.clone(),
                snapshot: None,
            });
            let transaction = &status.transaction_id;
            assert!(
                handle
                    .ensure_query_write(
                        None,
                        None,
                        &object,
                        Some(transaction),
                        (domain, 0),
                        Some(&proof)
                    )
                    .is_ok()
            );
            if commit {
                handle.commit_transaction(transaction).await.unwrap();
            } else {
                handle.rollback_transaction(transaction).await.unwrap();
            }
            let error = handle
                .ensure_query_write(None, None, &object, None, (domain, 0), Some(&proof))
                .unwrap_err();
            assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
        }
    }

    #[tokio::test]
    async fn commit_failure_keeps_registration_and_marks_failed() {
        let (manager, ledger) = ledger_manager(true);
        let handle = connect_ledger(&manager).await;
        let status = handle
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: false,
            })
            .await
            .unwrap();

        let (release, gate) = tokio::sync::oneshot::channel();
        *ledger.commit_gate.lock().unwrap() = Some(gate);
        ledger.fail_commit.store(true, Ordering::SeqCst);
        let id = status.transaction_id;
        let mut commit = std::pin::pin!(manager.commit_transaction(&id));
        let mut rollback = std::pin::pin!(manager.rollback_transaction(&id));
        std::future::poll_fn(|cx| {
            assert!(commit.as_mut().poll(cx).is_pending());
            assert!(
                rollback.as_mut().poll(cx).is_pending(),
                "rollback must find the transaction and wait for the in-flight commit"
            );
            std::task::Poll::Ready(())
        })
        .await;
        release.send(()).unwrap();
        let error = commit.await.expect_err("驱动提交失败必须上报");
        assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);

        // 提交失败且驱动明确报失败态：登记保留为 Failed，用户可以回滚。
        assert_eq!(
            handle.transaction().map(|open| open.state),
            Some(TransactionState::Failed)
        );
        ledger.fail_rollback.store(true, Ordering::SeqCst);
        rollback
            .await
            .expect_err("提交失败后仍须返回真实的回滚错误");
        assert_eq!(
            handle.transaction().map(|open| open.state),
            Some(TransactionState::Failed)
        );

        ledger.fail_rollback.store(false, Ordering::SeqCst);
        manager.rollback_transaction(&id).await.unwrap();
        manager.commit_transaction(&id).await.unwrap();
        manager.rollback_transaction(&id).await.unwrap();
        assert!(handle.transaction().is_none());
        assert_eq!(
            ledger
                .calls()
                .iter()
                .filter(|call| call.starts_with("commit "))
                .count(),
            1
        );
        assert_eq!(
            ledger
                .calls()
                .iter()
                .filter(|call| call.starts_with("rollback "))
                .count(),
            2
        );
    }
}
