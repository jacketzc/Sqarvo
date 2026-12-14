//! Bounded asynchronous admission into a synchronous ODBC session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCode, QueryId, Result, SessionId, TransactionId};
use sqarvo_driver_api::driver::{CommandReply, QueryCancellation};
use sqarvo_driver_api::{
    Capabilities, ConnectionParams, ConnectionTestReport, DatabaseFlavor, Driver, DriverDescriptor,
    DriverId, DriverSession, ExecuteRequest, ExecutionStart, ParameterizedExecuteRequest,
    ResultBatch, Secret, SessionContext, TransactionOptions, Warning,
};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use zeroize::Zeroizing;

use crate::native::{
    Operation, cancelled, closed, connect, connection_lost, connection_string, environment,
    invalid, limit, lock,
};
use crate::worker::{Request, Worker, identifier, missing_result, outcome_unknown};

const MAX_SESSIONS: usize = 16;
static SESSION_SLOTS: Semaphore = Semaphore::const_new(MAX_SESSIONS);

/// SQL Server SPI driver using the system's Microsoft ODBC Driver 18 registration.
pub struct SqlServerDriver {
    descriptor: DriverDescriptor,
}

impl SqlServerDriver {
    /// Construct the driver descriptor. The application registry is separate.
    pub fn new() -> Self {
        Self::default()
    }
}

impl Default for SqlServerDriver {
    fn default() -> Self {
        Self {
            descriptor: DriverDescriptor {
                id: DriverId::new("sqlserver").expect("static SQL Server driver ID"),
                display_name: "SQL Server (ODBC 18)".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                supported_databases: vec![DatabaseFlavor {
                    name: "SQL Server".to_owned(),
                    min_version: None,
                    max_version: None,
                }],
                capabilities: Capabilities {
                    transactions: true,
                    query_cancellation: true,
                    streaming_results: true,
                    multiple_statements: true,
                    parameterized_statements: true,
                    ddl_generation: true,
                    row_editing: true,
                    session_context: true,
                    server_side_pagination: true,
                    table_browse_sort_filter_total: true,
                    catalogs: true,
                    schemas: true,
                    metadata_functions: true,
                    metadata_procedures: true,
                    session_catalog_switch: true,
                    ..Capabilities::default()
                },
            },
        }
    }
}

fn permit() -> Result<tokio::sync::SemaphorePermit<'static>> {
    SESSION_SLOTS.try_acquire().map_err(|_| limit())
}

#[async_trait]
impl Driver for SqlServerDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        let permit = permit()?;
        let config = connection_string(params, secret)?;
        let verify_ca = params.tls == sqarvo_driver_api::TlsMode::VerifyCa;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let start = Instant::now();
            let env = environment()?;
            let conn = connect(&env, config)?;
            let latency = start.elapsed();
            let server_version = Some(Worker::new(&conn.0).product_version()?);
            let warnings = if verify_ca {
                vec![Warning {
                    code: "sqlserver.tls_verify_full".into(),
                    message: "SQL Server verifies both the certificate chain and the server name"
                        .into(),
                }]
            } else {
                Vec::new()
            };
            Ok(ConnectionTestReport {
                reachable: true,
                latency,
                server_version,
                warnings,
            })
        })
        .await
        .map_err(|_| closed())?
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        let permit = permit()?;
        let config = connection_string(params, secret)?;
        Ok(Box::new(Session::open(permit, config).await?))
    }
}

type Job = Box<dyn FnOnce(&mut Worker<'_>) + Send>;

#[derive(Default)]
struct Control {
    closed: AtomicBool,
    operation: Mutex<Option<Arc<Operation>>>,
    update_counts: Mutex<Option<(QueryId, Vec<u32>)>>,
}

impl Control {
    fn reserve(&self, cancellation: QueryCancellation) -> Result<Arc<Operation>> {
        let mut slot = lock(&self.operation);
        if self.closed.load(Ordering::Acquire) {
            return Err(closed());
        }
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if let Some(operation) = slot.as_ref() {
            return if operation.cancel.id() == cancellation.id() {
                Err(Error::already_exists(
                    ErrorCode::QUERY_ID_IN_USE,
                    "SQL Server query ID is already active",
                ))
            } else {
                Err(limit())
            };
        }
        let operation = Arc::new(Operation::new(cancellation));
        *slot = Some(operation.clone());
        Ok(operation)
    }

    fn get(&self, query_id: &QueryId) -> Option<Arc<Operation>> {
        lock(&self.operation)
            .as_ref()
            .filter(|op| op.cancel.id() == *query_id)
            .cloned()
    }

    fn release(&self, operation: &Arc<Operation>) {
        let mut slot = lock(&self.operation);
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, operation))
        {
            *slot = None;
        }
    }

    fn settle_query(&self, worker: &Worker<'_>, operation: &Arc<Operation>) {
        if worker.retired {
            // Cancellation can observe the operation slot as empty before the
            // worker sends its reply. Publish retirement before clearing that slot.
            self.closed.store(true, Ordering::Release);
        }
        if !worker.has_results() {
            self.release(operation);
        }
    }
}

pub(super) struct Session {
    id: SessionId,
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    control: Arc<Control>,
    ended: watch::Receiver<bool>,
}

impl Session {
    async fn open(
        permit: tokio::sync::SemaphorePermit<'static>,
        config: Zeroizing<Vec<u16>>,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel(1);
        let (ready_tx, ready_rx) = oneshot::channel();
        let (end, ended) = watch::channel(false);
        let control = Arc::new(Control::default());
        let session = Self {
            id: SessionId::new(),
            tx: Mutex::new(Some(tx)),
            control: control.clone(),
            ended,
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _lifetime = WorkerLifetime {
                control: control.clone(),
                ended: end,
            };
            run(config, rx, ready_tx, &control);
        });
        ready_rx.await.map_err(|_| closed())??;
        Ok(session)
    }

    fn sender(&self) -> Result<mpsc::Sender<Job>> {
        if self.control.closed.load(Ordering::Acquire) {
            return Err(closed());
        }
        lock(&self.tx).as_ref().cloned().ok_or_else(closed)
    }

    fn submit<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Worker<'_>) -> Result<T> + Send + 'static,
        dropped: fn() -> Error,
    ) -> Result<CommandReply<T>> {
        let (reply, receiver) = oneshot::channel();
        let control = self.control.clone();
        self.sender()?
            .try_send(Box::new(move |worker| {
                let result = work(worker);
                worker.retired |= result.as_ref().is_err_and(connection_lost);
                if worker.retired {
                    control.closed.store(true, Ordering::Release);
                }
                let _ = reply.send(result);
            }))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => limit(),
                mpsc::error::TrySendError::Closed(_) => closed(),
            })?;
        Ok(Box::pin(
            async move { receiver.await.map_err(|_| dropped())? },
        ))
    }

    fn execute_request(
        &self,
        request: Request,
        cancellation: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        let operation = self.control.reserve(cancellation)?;
        let control = self.control.clone();
        let current = operation.clone();
        let result = self.submit(
            move |worker| {
                let result = worker.query(request, &current);
                *lock(&control.update_counts) = result.as_ref().ok().map(|start| {
                    (
                        current.cancel.id(),
                        start
                            .statements
                            .iter()
                            .filter(|summary| !summary.has_result_set)
                            .map(|summary| summary.index)
                            .collect(),
                    )
                });
                control.settle_query(worker, &current);
                result
            },
            closed,
        );
        if result.is_err() {
            self.control.release(&operation);
        }
        result
    }

    pub(super) fn browse_command<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Worker<'_>, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<CommandReply<T>> {
        self.aux(QueryCancellation::new(QueryId::new()), work, closed, true)
    }

    pub(super) fn auxiliary<T: Send + 'static>(
        &self,
        cancellation: QueryCancellation,
        work: impl FnOnce(&mut Worker<'_>, &Operation) -> Result<T> + Send + 'static,
        dropped: fn() -> Error,
    ) -> Result<CommandReply<T>> {
        self.aux(cancellation, work, dropped, false)
    }

    fn aux<T: Send + 'static>(
        &self,
        cancellation: QueryCancellation,
        work: impl FnOnce(&mut Worker<'_>, &Operation) -> Result<T> + Send + 'static,
        dropped: fn() -> Error,
        preserve_browse: bool,
    ) -> Result<CommandReply<T>> {
        let operation = self.control.reserve(cancellation)?;
        let control = self.control.clone();
        let current = operation.clone();
        let result = self.submit(
            move |worker| {
                if !preserve_browse {
                    worker.browse = None;
                }
                let result = if current.cancel.is_cancelled() {
                    Err(cancelled())
                } else {
                    work(worker, &current)
                };
                let result = settle_auxiliary(result, &current, &mut worker.retired, dropped);
                control.release(&current);
                result
            },
            dropped,
        );
        if result.is_err() {
            self.control.release(&operation);
        }
        result
    }

    async fn discard(&self, query_id: &QueryId, interrupt: bool) -> Result<()> {
        {
            let mut counts = lock(&self.control.update_counts);
            if counts.as_ref().is_some_and(|(id, _)| id == query_id) {
                *counts = None;
            }
        }
        let Some(operation) = self.control.get(query_id) else {
            return Ok(());
        };
        if interrupt && let Some(attempt) = operation.request_cancel() {
            let _ = attempt.await;
        }
        let Ok(sender) = self.sender() else {
            return Ok(());
        };
        let control = self.control.clone();
        let (reply, receiver) = oneshot::channel();
        if sender
            .send(Box::new(move |worker| {
                let has_same_result = lock(&control.operation)
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &operation));
                if has_same_result {
                    worker.close_query();
                    control.release(&operation);
                }
                let _ = reply.send(());
            }))
            .await
            .is_ok()
        {
            let _ = receiver.await;
        }
        Ok(())
    }

    fn retire(&self) {
        self.control.closed.store(true, Ordering::Release);
        lock(&self.tx).take();
        if let Some(operation) = lock(&self.control.operation).as_ref() {
            operation.request_cancel();
        }
    }

    async fn wait_ended(&self) {
        let mut ended = self.ended.clone();
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

fn settle_auxiliary<T>(
    result: Result<T>,
    operation: &Operation,
    retired: &mut bool,
    unconfirmed: fn() -> Error,
) -> Result<T> {
    if operation.interrupted.load(Ordering::Acquire)
        && !operation.native_ack.load(Ordering::Acquire)
    {
        *retired = true;
        // Preserve any native failure already classified by the worker, including an
        // unknown transaction outcome, or a terminal state already verified by the worker.
        if !operation.terminal_confirmed.load(Ordering::Acquire) {
            return result.and_then(|_| Err(unconfirmed()));
        }
    }
    result
}

struct WorkerLifetime {
    control: Arc<Control>,
    ended: watch::Sender<bool>,
}

impl Drop for WorkerLifetime {
    fn drop(&mut self) {
        self.control.closed.store(true, Ordering::Release);
        lock(&self.control.operation).take();
        let _ = self.ended.send(true);
    }
}

fn run(
    config: Zeroizing<Vec<u16>>,
    mut jobs: mpsc::Receiver<Job>,
    ready: oneshot::Sender<Result<()>>,
    control: &Control,
) {
    let env = match environment() {
        Ok(env) => env,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    let conn = match connect(&env, config) {
        Ok(conn) => conn,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut worker = Worker::new(&conn.0);
    while let Some(job) = jobs.blocking_recv() {
        if control.closed.load(Ordering::Acquire) {
            break;
        }
        job(&mut worker);
        if worker.retired {
            break;
        }
    }
    control.closed.store(true, Ordering::Release);
    jobs.close();
    drop(jobs);
    worker.shutdown();
}

impl Drop for Session {
    fn drop(&mut self) {
        self.retire();
    }
}

fn request(request: ExecuteRequest, discard: bool) -> Request {
    Request {
        sql: request.sql,
        params: None,
        max_rows: request.max_rows,
        timeout: request.timeout,
        discard,
    }
}

fn matching(id: QueryId, cancellation: &QueryCancellation) -> Result<()> {
    if id == cancellation.id() {
        Ok(())
    } else {
        Err(invalid(
            "SQL Server query ID does not match the cancellation registration",
        ))
    }
}

#[async_trait]
impl DriverSession for Session {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn execute(&self, query: ExecuteRequest) -> Result<ExecutionStart> {
        let cancellation = QueryCancellation::new(query.query_id);
        self.execute_cancellable(query, cancellation).await
    }

    async fn execute_cancellable(
        &self,
        query: ExecuteRequest,
        cancellation: QueryCancellation,
    ) -> Result<ExecutionStart> {
        matching(query.query_id, &cancellation)?;
        self.execute_request(request(query, false), cancellation)?
            .await
    }

    fn dispatch_script(
        &self,
        query: ExecuteRequest,
        cancellation: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        matching(query.query_id, &cancellation)?;
        self.execute_request(request(query, true), cancellation)
    }

    fn dispatch_parameterized(
        &self,
        query: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        self.execute_request(
            Request {
                sql: query.sql,
                params: Some(query.params),
                max_rows: query.max_rows,
                timeout: query.timeout,
                discard: false,
            },
            QueryCancellation::new(query.query_id),
        )
    }

    async fn execute_parameterized(
        &self,
        query: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        self.dispatch_parameterized(query)?.await
    }

    fn table_data(&self) -> Option<&dyn sqarvo_driver_api::TableDataProvider> {
        Some(self)
    }

    fn metadata(&self) -> Option<&dyn sqarvo_driver_api::MetadataProvider> {
        Some(self)
    }

    fn supports_parameterized_statements(&self) -> bool {
        true
    }

    fn supports_multiple_statements(&self) -> bool {
        true
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        identifier(name).ok()
    }

    async fn fetch(
        &self,
        query_id: &QueryId,
        index: u32,
        cursor: Option<&str>,
        rows: u32,
    ) -> Result<ResultBatch> {
        if self.control.closed.load(Ordering::Acquire) {
            return Err(closed());
        }
        if cursor.is_none()
            && lock(&self.control.update_counts)
                .as_ref()
                .is_some_and(|(id, indices)| id == query_id && indices.contains(&index))
        {
            return Ok(ResultBatch {
                statement_index: index,
                rows: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }
        let operation = self.control.get(query_id).ok_or_else(missing_result)?;
        let control = self.control.clone();
        let cursor = cursor.map(str::to_owned);
        self.submit(
            move |worker| {
                let belongs = lock(&control.operation)
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &operation));
                if !belongs {
                    return Err(missing_result());
                }
                let result = worker.fetch(index, cursor.as_deref(), rows, &operation);
                control.settle_query(worker, &operation);
                result
            },
            closed,
        )?
        .await
    }

    async fn cancel(&self, query_id: &QueryId) -> Result<()> {
        self.discard(query_id, true).await
    }

    async fn close_query(&self, query_id: &QueryId) -> Result<()> {
        self.discard(query_id, false).await
    }

    async fn close(&self) -> Result<()> {
        self.retire();
        self.wait_ended().await;
        Ok(())
    }

    fn retire_unsettled_operation(&self) {
        self.retire();
    }

    fn is_retiring(&self) -> bool {
        self.control.closed.load(Ordering::Acquire)
    }

    async fn wait_unsettled_operation_retired(&self) -> bool {
        self.wait_ended().await;
        true
    }

    async fn abort_isolated(&self) -> bool {
        self.retire();
        true
    }

    async fn session_context(&self) -> Result<SessionContext> {
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            |worker, op| worker.context(op),
            closed,
        )?
        .await
    }

    async fn use_catalog(&self, catalog: &str) -> Result<()> {
        let catalog = catalog.to_owned();
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.use_catalog(op, &catalog),
            closed,
        )?
        .await
    }

    async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.begin(op, options),
            outcome_unknown,
        )?
        .await
    }

    fn dispatch_commit(&self, id: TransactionId) -> Result<CommandReply<()>> {
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.finish(op, id, true),
            outcome_unknown,
        )
    }

    async fn commit_transaction(&self, id: &TransactionId) -> Result<()> {
        self.dispatch_commit(*id)?.await
    }

    async fn rollback_transaction(&self, id: &TransactionId) -> Result<()> {
        let id = *id;
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.finish(op, id, false),
            outcome_unknown,
        )?
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unacknowledged_retirement_retains_the_transaction_outcome() {
        let operation = Operation::new(QueryCancellation::new(QueryId::new()));
        operation.cancel.cancel();
        operation.interrupted.store(true, Ordering::Release);
        let mut retired = false;
        let classified =
            settle_auxiliary::<()>(Err(outcome_unknown()), &operation, &mut retired, closed)
                .unwrap_err();
        let interrupted =
            settle_auxiliary(Ok(()), &operation, &mut retired, outcome_unknown).unwrap_err();
        for error in [classified, interrupted] {
            assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
            assert_eq!(error.category(), sqarvo_common::ErrorCategory::Unavailable);
        }
        operation.terminal_confirmed.store(true, Ordering::Release);
        settle_auxiliary(Ok(()), &operation, &mut retired, outcome_unknown).unwrap();
        assert!(retired);
    }
}
