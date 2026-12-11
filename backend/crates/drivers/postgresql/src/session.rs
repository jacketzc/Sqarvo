use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::TryStreamExt;
use sqarvo_common::{
    Error, ErrorCode, QueryId, Result, SessionId, StatementFailure, TransactionId,
};
use sqarvo_driver_api::driver::{CommandReply, QueryCancellation};
use sqarvo_driver_api::{
    CatalogKind, DriverSession, ExecuteRequest, ExecutionStart, IsolationLevel, MetadataProvider,
    ParameterizedExecuteRequest, ResultBatch, Row, SessionContext, StatementSummary,
    TransactionOptions, Value, sql_preview,
};
use tokio::sync::{Mutex, MutexGuard};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_postgres::{Client, RowStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::connect::{Transport, quiet};
use crate::error::{cancelled, deadline, disconnected, invalid_value, postgres, unsupported};
use crate::value::{Bind, PAGE_BYTES, columns, decode_row, result_limit};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BATCH_ROWS: u32 = 512;
const DEFAULT_BATCH_ROWS: u32 = 128;
const MAX_SQL_BYTES: usize = 1024 * 1024;
const MAX_SCRIPT_ROWS: usize = 2048;

#[derive(Clone)]
pub(crate) struct Session(Arc<PhysicalSession>);

impl std::ops::Deref for Session {
    type Target = PhysicalSession;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub(crate) struct PhysicalSession {
    pub(crate) id: SessionId,
    pub(crate) database: String,
    pub(crate) version: String,
    pub(crate) client: Client,
    connection: JoinHandle<()>,
    closed: AtomicBool,
    transport: Transport,
    standard_strings: Arc<AtomicBool>,
    // Each physical connection has one protocol owner. Keep the async mutex
    // across I/O to prevent a cancel from reaching a different operation.
    state: Arc<Mutex<State>>,
    active: SyncMutex<Option<Operation>>,
}

#[derive(Default)]
pub(crate) struct State {
    cursor: Option<Cursor>,
    buffered: Option<Buffered>,
    transaction: Option<TransactionId>,
    last_finished: Option<TransactionId>,
    manual_transaction: bool,
}

impl State {
    pub(crate) fn in_transaction(&self) -> bool {
        self.transaction.is_some() || self.manual_transaction
    }
}

struct Buffered {
    id: QueryId,
    sets: Vec<CachedRows>,
}

#[derive(Default)]
struct CachedRows {
    rows: VecDeque<(Row, usize)>,
    token: Option<String>,
}

impl CachedRows {
    fn take(&mut self, index: u32, limit: u32) -> ResultBatch {
        let mut rows = Vec::new();
        let mut bytes = 0;
        while let Some((_, size)) = self.rows.front() {
            if rows.len() >= limit as usize || bytes + size > PAGE_BYTES {
                break;
            }
            bytes += size;
            rows.push(self.rows.pop_front().expect("row observed before pop").0);
        }
        self.token = (!self.rows.is_empty()).then(|| Uuid::new_v4().to_string());
        ResultBatch {
            statement_index: index,
            rows,
            has_more: self.token.is_some(),
            next_cursor: self.token.clone(),
        }
    }
}

#[derive(Clone)]
struct Operation {
    id: QueryId,
    signal: CancellationToken,
    caller: QueryCancellation,
    deadline: Instant,
}

impl Operation {
    fn new(request: &ExecuteRequest, caller: QueryCancellation) -> Self {
        Self {
            id: request.query_id,
            signal: CancellationToken::new(),
            caller,
            deadline: Instant::now()
                + request
                    .timeout
                    .unwrap_or(DEFAULT_TIMEOUT)
                    .min(DEFAULT_TIMEOUT),
        }
    }

    async fn interruption(&self) -> Error {
        loop {
            if self.caller.is_cancelled() {
                return cancelled();
            }
            tokio::select! {
                () = self.signal.cancelled() => return cancelled(),
                () = sleep_until(self.deadline) => return deadline(),
                () = tokio::time::sleep(Duration::from_millis(25)) => {}
            }
        }
    }

    fn check(&self) -> Result<()> {
        if self.caller.is_cancelled() || self.signal.is_cancelled() {
            return Err(cancelled());
        }
        if Instant::now() >= self.deadline {
            return Err(deadline());
        }
        Ok(())
    }
}

struct Cursor {
    stream: Pin<Box<RowStream>>,
    operation: Operation,
    token: String,
    pending: Option<(Row, usize)>,
    done: bool,
}

impl Cursor {
    async fn read(
        &mut self,
        max_rows: u32,
    ) -> std::result::Result<Result<Vec<Row>>, tokio_postgres::Error> {
        let mut rows = Vec::new();
        let mut bytes = 0;
        loop {
            let (row, size) = if let Some(pending) = self.pending.take() {
                pending
            } else {
                let Some(native) = self.stream.as_mut().try_next().await? else {
                    self.done = true;
                    break;
                };
                match decode_row(&native) {
                    Ok(row) => row,
                    Err(error) => return Ok(Err(error)),
                }
            };
            if bytes + size > PAGE_BYTES || rows.len() >= max_rows as usize {
                self.pending = Some((row, size));
                break;
            }
            rows.push(row);
            bytes += size;
        }
        Ok(Ok(rows))
    }

    async fn cache(
        &mut self,
        rows_left: &mut usize,
        bytes_left: &mut usize,
    ) -> std::result::Result<Result<CachedRows>, tokio_postgres::Error> {
        let mut rows = VecDeque::new();
        while let Some(native) = self.stream.as_mut().try_next().await? {
            let (row, size) = match decode_row(&native) {
                Ok(row) => row,
                Err(error) => return Ok(Err(error)),
            };
            if *rows_left == 0 || size > *bytes_left {
                return Ok(Err(result_limit()));
            }
            *rows_left -= 1;
            *bytes_left -= size;
            rows.push_back((row, size));
        }
        self.done = true;
        Ok(Ok(CachedRows { rows, token: None }))
    }

    async fn drain(&mut self) -> std::result::Result<(), tokio_postgres::Error> {
        while self.stream.as_mut().try_next().await?.is_some() {}
        self.done = true;
        Ok(())
    }

    fn batch(&mut self, rows: Vec<Row>) -> ResultBatch {
        self.token = Uuid::new_v4().to_string();
        ResultBatch {
            statement_index: 0,
            rows,
            has_more: !self.done,
            next_cursor: (!self.done).then(|| self.token.clone()),
        }
    }
}

/// Dropping a polled native future without a settled outcome retires the socket.
struct InFlight<'a> {
    session: &'a Session,
    armed: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.session.retire();
        }
    }
}

impl Session {
    pub(crate) fn new(
        client: Client,
        connection: JoinHandle<()>,
        transport: Transport,
        database: String,
        version: String,
        standard_strings: Arc<AtomicBool>,
    ) -> Self {
        Self(Arc::new(PhysicalSession {
            id: SessionId::new(),
            database,
            version,
            client,
            connection,
            closed: AtomicBool::new(false),
            transport,
            standard_strings,
            state: Arc::new(Mutex::new(State::default())),
            active: SyncMutex::new(None),
        }))
    }

    fn active(&self) -> std::sync::MutexGuard<'_, Option<Operation>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) async fn idle(&self) -> Result<MutexGuard<'_, State>> {
        let state = self.state.lock().await;
        self.ensure_open()?;
        if state.cursor.is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::QUERY_LIMIT_REACHED,
                "Finish or close the current PostgreSQL result before another operation",
            ));
        }
        Ok(state)
    }

    pub(crate) fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::failed_precondition(
                ErrorCode::from_static("postgresql.session_closed"),
                "PostgreSQL session is closed",
            ));
        }
        if self.connection.is_finished() || self.client.is_closed() {
            return Err(disconnected());
        }
        Ok(())
    }

    pub(crate) fn retire(&self) {
        self.closed.store(true, Ordering::Release);
        self.connection.abort();
    }

    pub(crate) async fn bounded<T>(
        &self,
        future: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>,
    ) -> Result<T> {
        let mut guard = InFlight {
            session: self,
            armed: true,
        };
        let result = timeout(DEFAULT_TIMEOUT, quiet(future))
            .await
            .map_err(|_| deadline())?;
        guard.armed = false;
        result.map_err(|error| postgres(&error))
    }

    async fn native<T>(
        &self,
        operation: &Operation,
        future: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>,
    ) -> Result<T> {
        let mut guard = InFlight {
            session: self,
            armed: true,
        };
        let mut future = std::pin::pin!(quiet(future));
        tokio::select! {
            biased;
            result = &mut future => {
                guard.armed = false;
                result.map_err(|error| postgres(&error))
            }
            reason = operation.interruption() => {
                let cancel = quiet(self.transport.cancel(self.client.cancel_token()));
                if let Ok((Ok(()), Err(error))) = timeout(CLEANUP_TIMEOUT, async {
                    tokio::join!(cancel, future)
                }).await
                    && error.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED)
                {
                    guard.armed = false;
                }
                // An unconfirmed cancel may still reach the backend. The
                // connection is retired before another statement can run.
                Err(reason)
            }
        }
    }

    async fn read_cursor(&self, cursor: &mut Cursor, limit: u32) -> Result<ResultBatch> {
        let operation = cursor.operation.clone();
        let result = self.native(&operation, cursor.read(limit)).await?;
        match result {
            Ok(rows) => Ok(cursor.batch(rows)),
            Err(error) => {
                self.native(&operation, cursor.drain()).await?;
                Err(error)
            }
        }
    }

    async fn start(
        &self,
        request: ExecuteRequest,
        values: &[Value],
        caller: QueryCancellation,
    ) -> Result<ExecutionStart> {
        if request.sql.len() > MAX_SQL_BYTES {
            return Err(result_limit());
        }
        if caller.id() != request.query_id {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Query cancellation ID does not match",
            ));
        }
        let segments = crate::script::segments(&request.sql)?;
        let mut state = self.idle().await?;
        state.buffered = None;
        let operation = Operation::new(&request, caller);
        operation.check()?;
        *self.active() = Some(operation.clone());
        let result = if let Some(segments) = segments.filter(|segments| segments.len() > 1) {
            if values.is_empty() {
                self.run_script(&mut state, &operation, &segments, request.max_rows, false)
                    .await
            } else {
                Err(unsupported(
                    "PostgreSQL parameters require a single native statement",
                ))
            }
        } else {
            self.start_inner(&mut state, &operation, &request, values)
                .await
        };
        if state.cursor.is_none() {
            self.active().take();
        }
        result
    }

    async fn prepare(
        &self,
        state: &State,
        operation: &Operation,
        sql: &str,
    ) -> Result<(tokio_postgres::Statement, StatementSummary, Option<bool>)> {
        operation.check()?;
        let transaction = crate::catalog::transaction_command(sql);
        if state.transaction.is_some() && transaction.is_some() {
            return Err(unsupported(
                "Use the transaction controls for the active PostgreSQL transaction",
            ));
        }
        let statement = self.native(operation, self.client.prepare(sql)).await?;
        operation.check()?;
        let summary = StatementSummary {
            index: 0,
            sql_preview: sql_preview(sql),
            columns: columns(&statement),
            rows_affected: None,
            has_result_set: !statement.columns().is_empty(),
            elapsed: None,
        };
        Ok((statement, summary, transaction))
    }

    async fn open_cursor(
        &self,
        operation: &Operation,
        statement: &tokio_postgres::Statement,
        params: Vec<Bind<'_>>,
    ) -> std::result::Result<Cursor, tokio_postgres::Error> {
        Ok(Cursor {
            stream: Box::pin(self.client.query_raw(statement, params).await?),
            operation: operation.clone(),
            pending: None,
            token: String::new(),
            done: false,
        })
    }

    async fn start_inner(
        &self,
        state: &mut State,
        operation: &Operation,
        request: &ExecuteRequest,
        values: &[Value],
    ) -> Result<ExecutionStart> {
        let started = Instant::now();
        let (statement, mut summary, transaction) =
            self.prepare(state, operation, &request.sql).await?;
        if statement.params().len() != values.len() {
            return Err(invalid_value());
        }
        let params = values
            .iter()
            .zip(statement.params())
            .map(|(value, ty)| Bind::checked(value, ty))
            .collect::<Result<Vec<_>>>()?;
        // BindComplete can arrive just before an ErrorResponse. Keep the first
        // read in the same cancellation scope so a native error settles it.
        let (mut cursor, rows) = self
            .native(operation, async {
                let mut cursor = self.open_cursor(operation, &statement, params).await?;
                let rows = if summary.has_result_set {
                    cursor.read(batch_size(request.max_rows)).await?
                } else {
                    cursor.drain().await?;
                    Ok(Vec::new())
                };
                Ok((cursor, rows))
            })
            .await?;
        let first_batch = if summary.has_result_set {
            let rows = match rows {
                Ok(rows) => rows,
                Err(error) => {
                    self.native(operation, cursor.drain()).await?;
                    return Err(error);
                }
            };
            let batch = cursor.batch(rows);
            if cursor.done {
                summary.rows_affected = cursor.stream.rows_affected();
            } else {
                state.cursor = Some(cursor);
            }
            Some(batch)
        } else {
            summary.rows_affected = cursor.stream.rows_affected();
            if let Some(transaction) = transaction {
                state.manual_transaction = transaction;
            }
            None
        };
        summary.elapsed = Some(started.elapsed());
        Ok(ExecutionStart::single(summary, first_batch))
    }

    async fn run_script(
        &self,
        state: &mut State,
        operation: &Operation,
        statements: &[&str],
        max_rows: Option<u32>,
        discard: bool,
    ) -> Result<ExecutionStart> {
        let mut summaries = Vec::new();
        let mut sets = Vec::new();
        let mut first_batch = None;
        let mut bytes_left = PAGE_BYTES;
        let mut rows_left = MAX_SCRIPT_ROWS;
        for (index, sql) in statements.iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| result_limit())?;
            let result = async {
                if statements.len() > 1 && !self.standard_strings.load(Ordering::Acquire) {
                    return Err(unsupported(
                        "PostgreSQL scripts require standard_conforming_strings to be on",
                    ));
                }
                let started = Instant::now();
                let (statement, mut summary, transaction) =
                    self.prepare(state, operation, sql).await?;
                if !statement.params().is_empty() {
                    return Err(invalid_value());
                }
                let (mut cursor, cached) = self
                    .native(operation, async {
                        let mut cursor =
                            self.open_cursor(operation, &statement, Vec::new()).await?;
                        let cached = if discard || !summary.has_result_set {
                            cursor.drain().await?;
                            Ok(CachedRows::default())
                        } else {
                            cursor.cache(&mut rows_left, &mut bytes_left).await?
                        };
                        Ok((cursor, cached))
                    })
                    .await?;
                let cached = match cached {
                    Ok(cached) => cached,
                    Err(error) => {
                        self.native(operation, cursor.drain()).await?;
                        return Err(error);
                    }
                };
                if let Some(transaction) = transaction {
                    state.manual_transaction = transaction;
                }
                summary.index = index;
                summary.rows_affected = cursor.stream.rows_affected();
                summary.elapsed = Some(started.elapsed());
                Ok((summary, cached))
            }
            .await;
            let (summary, mut cached) = result.map_err(|error: Error| {
                error.with_statement_failure(StatementFailure {
                    failed_index: index,
                    completed_statements: index,
                })
            })?;
            if !discard {
                if summary.has_result_set && first_batch.is_none() {
                    first_batch = Some(cached.take(index, batch_size(max_rows)));
                }
                summaries.push(summary);
                sets.push(cached);
            }
        }
        if discard {
            return Ok(ExecutionStart::script_complete());
        }
        state.buffered = Some(Buffered {
            id: operation.id,
            sets,
        });
        Ok(ExecutionStart {
            statements: summaries,
            first_batch,
            edit_target: None,
        })
    }

    async fn end_transaction(&self, id: &TransactionId, commit: bool) -> Result<()> {
        let mut state = self.idle().await?;
        if state.last_finished.as_ref() == Some(id) {
            return Ok(());
        }
        if state.transaction.as_ref() != Some(id) {
            return Err(Error::not_found(
                ErrorCode::TRANSACTION_NOT_FOUND,
                "PostgreSQL transaction does not exist",
            ));
        }
        if commit {
            // COMMIT of an already aborted PostgreSQL transaction reports a
            // ROLLBACK command tag. Refuse it before dispatch so rollback stays usable.
            self.bounded(self.client.simple_query("SELECT 1")).await?;
        }
        let result = self
            .bounded(
                self.client
                    .batch_execute(if commit { "COMMIT" } else { "ROLLBACK" }),
            )
            .await;
        if result.is_ok() {
            state.transaction = None;
            state.last_finished = Some(*id);
        } else if commit {
            // A failing COMMIT can end the transaction (e.g. deferred constraints).
            // Refuse further commands unless the native transaction is known.
            self.retire();
        }
        result
    }
}

impl Drop for PhysicalSession {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

#[async_trait]
impl DriverSession for Session {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        let cancel = QueryCancellation::new(request.query_id);
        self.start(request, &[], cancel).await
    }

    async fn execute_cancellable(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        self.start(request, &[], cancel).await
    }

    fn supports_multiple_statements(&self) -> bool {
        true
    }

    fn dispatch_script(
        &self,
        request: ExecuteRequest,
        caller: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        if request.sql.len() > MAX_SQL_BYTES {
            return Err(result_limit());
        }
        if caller.id() != request.query_id {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Query cancellation ID does not match",
            ));
        }
        let mut state = self.state.clone().try_lock_owned().map_err(|_| {
            Error::failed_precondition(
                ErrorCode::QUERY_LIMIT_REACHED,
                "PostgreSQL physical session is busy",
            )
        })?;
        self.ensure_open()?;
        if state.cursor.is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::QUERY_LIMIT_REACHED,
                "PostgreSQL has an open result stream",
            ));
        }
        let session = self.clone();
        let operation = Operation::new(&request, caller);
        operation.check()?;
        *self.active() = Some(operation.clone());
        let task = tokio::spawn(async move {
            state.buffered = None;
            let result = async {
                let statements =
                    crate::script::segments(&request.sql)?.unwrap_or_else(|| vec![&request.sql]);
                session
                    .run_script(&mut state, &operation, &statements, None, true)
                    .await
            }
            .await;
            session.active().take();
            result
        });
        Ok(Box::pin(
            async move { task.await.map_err(|_| disconnected())? },
        ))
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        crate::catalog::valid_name(name).then(|| crate::catalog::quote(name))
    }

    fn supports_parameterized_statements(&self) -> bool {
        true
    }

    async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        let execute = ExecuteRequest {
            query_id: request.query_id,
            sql: request.sql,
            max_rows: request.max_rows,
            timeout: request.timeout,
        };
        self.start(
            execute,
            &request.params,
            QueryCancellation::new(request.query_id),
        )
        .await
    }

    async fn fetch(
        &self,
        query_id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        max_rows: u32,
    ) -> Result<ResultBatch> {
        let mut state = self.state.lock().await;
        self.ensure_open()?;
        if let Some(buffered) = state
            .buffered
            .as_mut()
            .filter(|buffered| buffered.id == *query_id)
        {
            let set = buffered
                .sets
                .get_mut(statement_index as usize)
                .ok_or_else(|| {
                    Error::not_found(
                        ErrorCode::QUERY_NOT_FOUND,
                        "PostgreSQL statement result is unavailable",
                    )
                })?;
            if set.token.as_deref() != cursor {
                return Err(Error::invalid_argument(
                    ErrorCode::TABLE_DATA_CURSOR_INVALID,
                    "Invalid PostgreSQL result cursor",
                ));
            }
            return Ok(set.take(statement_index, batch_size(Some(max_rows))));
        }
        let current = state
            .cursor
            .as_ref()
            .filter(|current| current.operation.id == *query_id)
            .ok_or_else(|| {
                Error::not_found(
                    ErrorCode::QUERY_NOT_FOUND,
                    "PostgreSQL query result is unavailable",
                )
            })?;
        if statement_index != 0 || cursor != Some(&current.token) {
            return Err(Error::invalid_argument(
                ErrorCode::TABLE_DATA_CURSOR_INVALID,
                "Invalid PostgreSQL result cursor",
            ));
        }
        let mut current = state.cursor.take().expect("cursor validated under lock");
        let result = self
            .read_cursor(&mut current, batch_size(Some(max_rows)))
            .await;
        if result.is_ok() && !current.done {
            state.cursor = Some(current);
        } else {
            self.active().take();
        }
        result
    }

    async fn cancel(&self, query_id: &QueryId) -> Result<()> {
        let operation = self
            .active()
            .as_ref()
            .filter(|active| active.id == *query_id)
            .cloned();
        if let Some(operation) = operation {
            operation.signal.cancel();
            let mut state = self.state.lock().await;
            if state
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.operation.id == *query_id)
            {
                let mut cursor = state.cursor.take().expect("cursor validated under lock");
                let result = self.native(&operation, cursor.drain()).await;
                self.active().take();
                if let Err(error) = result
                    && error.code() != ErrorCode::QUERY_CANCELLED
                {
                    return Err(error);
                }
            }
        } else if let Ok(mut state) = self.state.try_lock()
            && state
                .buffered
                .as_ref()
                .is_some_and(|buffered| buffered.id == *query_id)
        {
            state.buffered = None;
        }
        Ok(())
    }

    async fn close_query(&self, query_id: &QueryId) -> Result<()> {
        let mut state = self.state.lock().await;
        if state
            .buffered
            .as_ref()
            .is_some_and(|buffered| buffered.id == *query_id)
        {
            state.buffered = None;
        }
        if state
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.operation.id == *query_id)
        {
            let mut cursor = state.cursor.take().expect("cursor validated under lock");
            let mut cleanup = cursor.operation.clone();
            cleanup.deadline = Instant::now() + CLEANUP_TIMEOUT;
            let result = self.native(&cleanup, cursor.drain()).await;
            self.active().take();
            return result;
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        self.retire();
        *self.state.lock().await = State::default();
        self.active().take();
        Ok(())
    }

    async fn abort_isolated(&self) -> bool {
        self.retire();
        true
    }

    fn retire_unsettled_operation(&self) {
        self.retire();
    }

    async fn wait_unsettled_operation_retired(&self) -> bool {
        timeout(CLEANUP_TIMEOUT, async {
            while !self.connection.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok()
    }

    fn table_data(&self) -> Option<&dyn sqarvo_driver_api::TableDataProvider> {
        Some(self)
    }

    fn metadata(&self) -> Option<&dyn MetadataProvider> {
        Some(self)
    }

    async fn session_context(&self) -> Result<SessionContext> {
        let state = self.state.lock().await;
        self.ensure_open()?;
        Ok(SessionContext {
            default_catalog: Some(self.database.clone()),
            catalog_kind: CatalogKind::Database,
            sql_mode: None,
            transaction_open: Some(state.transaction.is_some() || state.manual_transaction),
        })
    }

    async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
        let mut state = self.idle().await?;
        if state.transaction.is_some() || state.manual_transaction {
            return Err(Error::already_exists(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "PostgreSQL transaction is already active",
            ));
        }
        let isolation = match options.isolation {
            IsolationLevel::Unspecified => "",
            IsolationLevel::ReadCommitted => " ISOLATION LEVEL READ COMMITTED",
            IsolationLevel::RepeatableRead => " ISOLATION LEVEL REPEATABLE READ",
            IsolationLevel::Serializable => " ISOLATION LEVEL SERIALIZABLE",
            IsolationLevel::ReadUncommitted | IsolationLevel::Snapshot => {
                return Err(unsupported(
                    "PostgreSQL cannot provide the requested isolation level",
                ));
            }
        };
        let access = if options.read_only {
            " READ ONLY"
        } else {
            " READ WRITE"
        };
        self.bounded(
            self.client
                .batch_execute(&format!("BEGIN{isolation}{access}")),
        )
        .await?;
        let id = TransactionId::new();
        state.transaction = Some(id);
        Ok(id)
    }

    async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.end_transaction(transaction_id, true).await
    }

    async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.end_transaction(transaction_id, false).await
    }
}

fn batch_size(requested: Option<u32>) -> u32 {
    requested
        .filter(|rows| *rows > 0)
        .unwrap_or(DEFAULT_BATCH_ROWS)
        .min(MAX_BATCH_ROWS)
}
