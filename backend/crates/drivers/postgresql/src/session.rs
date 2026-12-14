use std::collections::VecDeque;
use std::future::Future;
use std::net::SocketAddr;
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
use crate::error::{
    RESULT_UNREADABLE, cancelled, commit_error, deadline, disconnected, invalid_value,
    outcome_unknown, postgres, result_unreadable, unsupported,
};
use crate::query_edit::{self, Candidate};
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
    peer: SocketAddr,
    frame_limit: Arc<AtomicBool>,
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
    pub(crate) browse_origins:
        std::collections::HashMap<sqarvo_driver_api::QualifiedName, crate::table::BrowseOrigin>,
    pub(crate) browse_versions: Option<crate::table::BrowseVersions>,
}

impl State {
    pub(crate) fn in_transaction(&self) -> bool {
        self.transaction.is_some() || self.manual_transaction
    }
}

struct Buffered {
    id: QueryId,
    generation: Uuid,
    sets: Vec<CachedRows>,
    expiry: CancellationToken,
}

impl Drop for Buffered {
    fn drop(&mut self) {
        self.expiry.cancel();
    }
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
    generation: Uuid,
    signal: CancellationToken,
    caller: QueryCancellation,
    deadline: Instant,
}

impl Operation {
    fn new(request: &ExecuteRequest, caller: QueryCancellation) -> Self {
        Self {
            id: request.query_id,
            generation: Uuid::new_v4(),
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
    edit_candidate: Option<Candidate>,
    edit_target: Option<sqarvo_driver_api::QueryEditTarget>,
    stream: Pin<Box<RowStream>>,
    operation: Operation,
    token: String,
    pending: Option<(Row, usize)>,
    done: bool,
    expiry: Option<CancellationToken>,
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
                if let Some(candidate) = self.edit_candidate.take() {
                    match candidate.observe(native.columns()) {
                        Ok(target) => self.edit_target = target,
                        Err(error) => return Ok(Err(error)),
                    }
                }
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

impl Drop for Cursor {
    fn drop(&mut self) {
        if let Some(expiry) = &self.expiry {
            expiry.cancel();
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
    #[allow(clippy::too_many_arguments)] // Connection facts move together into their sole owner.
    pub(crate) fn new(
        client: Client,
        connection: JoinHandle<()>,
        transport: Transport,
        database: String,
        version: String,
        standard_strings: Arc<AtomicBool>,
        peer: SocketAddr,
        frame_limit: Arc<AtomicBool>,
    ) -> Self {
        Self(Arc::new(PhysicalSession {
            id: SessionId::new(),
            database,
            version,
            client,
            connection,
            closed: AtomicBool::new(false),
            transport,
            peer,
            frame_limit,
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
        dispatched: bool,
        confirmed: impl FnOnce(&T) -> bool,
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
                result.map_err(|error| self.execution_error(&error, dispatched))
            }
            reason = operation.interruption() => {
                let cancel = self.transport.cancel(self.peer, self.client.cancel_token());
                let result = timeout(CLEANUP_TIMEOUT, quiet(async {
                    let (cancel, result) = tokio::join!(cancel, future);
                    let synchronized = cancel.is_ok()
                        && result.as_ref().is_err_and(confirmed_interrupt)
                        // EOF on the cancel socket precedes this Sync. A racing
                        // timeout can supply the same SQLSTATE; Sync crosses
                        // the target backend's command-read interrupt check
                        // without running user SQL or changing a transaction.
                        && self.client.check_connection().await.is_ok();
                    (result, synchronized)
                })).await;
                match result {
                    Ok((Err(error), synchronized)) if error.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {
                        guard.armed = !synchronized;
                        Err(reason)
                    }
                    Ok((Ok(value), _)) if confirmed(&value) => Ok(value),
                    Ok((Err(error), _)) if error.as_db_error().is_some() => Err(self.execution_error(&error, dispatched)),
                    _ if dispatched => Err(outcome_unknown(self.frame_limit.load(Ordering::Acquire))),
                    _ => Err(reason),
                }
                // Even a successful command may have raced with a late CancelRequest.
                // The guard retires the socket unless cancellation was acknowledged.
            }
        }
    }

    fn execution_error(&self, error: &tokio_postgres::Error, dispatched: bool) -> Error {
        let mapped = postgres(error);
        if dispatched
            && (matches!(mapped.category(), sqarvo_common::ErrorCategory::Unavailable)
                || mapped.code() == ErrorCode::SESSION_NOT_FOUND)
        {
            self.retire();
            outcome_unknown(self.frame_limit.load(Ordering::Acquire))
        } else {
            mapped
        }
    }

    async fn read_cursor(&self, cursor: &mut Cursor, limit: u32) -> Result<ResultBatch> {
        let operation = cursor.operation.clone();
        let rows = self
            .native(
                &operation,
                async {
                    let rows = cursor.read(limit).await?;
                    if rows.is_err() {
                        cursor.drain().await?;
                    }
                    Ok((rows, cursor.done))
                },
                true,
                |(_, done)| *done,
            )
            .await?
            .0;
        match rows {
            Ok(rows) => Ok(cursor.batch(rows)),
            Err(_) => Err(result_unreadable(cursor.stream.rows_affected())),
        }
    }

    fn watch_cursor(&self, cursor: &mut Cursor) {
        let weak = Arc::downgrade(&self.0);
        let operation = cursor.operation.clone();
        let expiry = CancellationToken::new();
        cursor.expiry = Some(expiry.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = expiry.cancelled() => return,
                _ = operation.interruption() => {}
            }
            let Some(session) = weak.upgrade().map(Session) else {
                return;
            };
            let mut state = session.state.lock().await;
            if state
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.operation.generation == operation.generation)
            {
                let mut cursor = state.cursor.take().expect("cursor validated under lock");
                let _ = session
                    .native(&operation, cursor.drain(), true, |()| true)
                    .await;
                session.active().take();
            }
        });
    }

    fn buffered(&self, operation: &Operation, sets: Vec<CachedRows>) -> Buffered {
        let weak = Arc::downgrade(&self.0);
        let deadline = operation.deadline;
        let generation = operation.generation;
        let expiry = CancellationToken::new();
        let disarm = expiry.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = disarm.cancelled() => return,
                () = sleep_until(deadline) => {}
            }
            let Some(session) = weak.upgrade() else {
                return;
            };
            let mut state = session.state.lock().await;
            if state
                .buffered
                .as_ref()
                .is_some_and(|result| result.generation == generation)
            {
                state.buffered = None;
            }
        });
        Buffered {
            id: operation.id,
            generation,
            sets,
            expiry,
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
            Box::pin(self.start_inner(&mut state, &operation, &request, values)).await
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
        self.ensure_open()?;
        let transaction = crate::catalog::transaction_command(sql);
        if state.transaction.is_some() && transaction.is_some() {
            return Err(unsupported(
                "Use the transaction controls for the active PostgreSQL transaction",
            ));
        }
        let statement = self
            .native(operation, self.client.prepare(sql), false, |_| true)
            .await?;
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
        Ok(Self::make_cursor(
            operation,
            self.client.query_raw(statement, params).await?,
            None,
        ))
    }

    fn make_cursor(
        operation: &Operation,
        stream: RowStream,
        edit_candidate: Option<Candidate>,
    ) -> Cursor {
        Cursor {
            edit_candidate,
            edit_target: None,
            stream: Box::pin(stream),
            operation: operation.clone(),
            pending: None,
            token: String::new(),
            done: false,
            expiry: None,
        }
    }

    async fn probe_query_edit(
        &self,
        state: &State,
        operation: &Operation,
        projection: sqarvo_sql_analysis::DirectProjection,
        statement: &tokio_postgres::Statement,
    ) -> Result<Option<Candidate>> {
        // Keep optional catalog errors out of the user's transaction.
        let scope = if state.in_transaction() {
            Some(crate::table::WriteScope::open(self, true, false).await?)
        } else {
            None
        };
        let result = self
            .native(
                operation,
                query_edit::prepare(self, projection, statement),
                false,
                |_| true,
            )
            .await;
        if let Some(scope) = scope
            && self.ensure_open().is_ok()
        {
            scope.finish(result.is_ok()).await?;
        }
        operation.check()?;
        self.ensure_open()?;
        Ok(result.ok().flatten())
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
        // BindComplete can precede ErrorResponse. Read the first native result
        // in the same cancellation scope. Statements that can return a write
        // receipt are settled before exposing rows since Fetch has no receipt.
        let receipt = crate::script::receipt(&request.sql);
        let cache = summary.has_result_set && !receipt.can_stream();
        let candidate = if !cache
            && self.standard_strings.load(Ordering::Acquire)
            && let Some(projection) =
                sqarvo_sql_analysis::DirectProjection::parse_postgresql(&request.sql)
        {
            self.probe_query_edit(state, operation, projection, &statement)
                .await?
        } else {
            None
        };
        let (mut cursor, rows, cached) = self
            .native(
                operation,
                async {
                    let mut cursor = if let Some(candidate) = candidate {
                        let stream =
                            query_edit::execute(&self.client, &request.sql, &statement, params)
                                .await?;
                        Self::make_cursor(operation, stream, Some(candidate))
                    } else {
                        self.open_cursor(operation, &statement, params).await?
                    };
                    let mut rows = Ok(Vec::new());
                    let mut cached = Ok(CachedRows::default());
                    if cache {
                        let (mut rows_left, mut bytes_left) = (MAX_SCRIPT_ROWS, PAGE_BYTES);
                        cached = cursor.cache(&mut rows_left, &mut bytes_left).await?;
                    } else if summary.has_result_set {
                        rows = cursor.read(batch_size(request.max_rows)).await?;
                    }
                    if !summary.has_result_set || rows.is_err() || cached.is_err() {
                        cursor.drain().await?;
                    }
                    Ok((cursor, rows, cached))
                },
                true,
                |(cursor, _, _)| cursor.done,
            )
            .await?;
        let affected = receipt.reported_count(cursor.stream.rows_affected());
        let edit_target = cursor.edit_target.take();
        let rows = rows.map_err(|_| result_unreadable(affected))?;
        let first_batch = if cache {
            let mut cached = cached.map_err(|_| result_unreadable(affected))?;
            let batch = cached.take(0, batch_size(request.max_rows));
            if batch.has_more {
                state.buffered = Some(self.buffered(operation, vec![cached]));
            }
            summary.rows_affected = affected;
            Some(batch)
        } else if summary.has_result_set {
            let batch = cursor.batch(rows);
            if cursor.done {
                summary.rows_affected = affected;
            } else {
                self.watch_cursor(&mut cursor);
                state.cursor = Some(cursor);
            }
            Some(batch)
        } else {
            summary.rows_affected = affected;
            if let Some(transaction) = transaction {
                state.manual_transaction = transaction;
            }
            None
        };
        summary.elapsed = Some(started.elapsed());
        let mut start = ExecutionStart::single(summary, first_batch);
        start.edit_target = edit_target;
        Ok(start)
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
                let (cursor, cached) = self
                    .native(
                        operation,
                        async {
                            let mut cursor =
                                self.open_cursor(operation, &statement, Vec::new()).await?;
                            let cached = if discard || !summary.has_result_set {
                                cursor.drain().await?;
                                Ok(CachedRows::default())
                            } else {
                                let cached = cursor.cache(&mut rows_left, &mut bytes_left).await?;
                                if cached.is_err() {
                                    cursor.drain().await?;
                                }
                                cached
                            };
                            Ok((cursor, cached))
                        },
                        true,
                        |(cursor, _)| cursor.done,
                    )
                    .await?;
                let affected =
                    crate::script::receipt(sql).reported_count(cursor.stream.rows_affected());
                let cached = cached.map_err(|_| result_unreadable(affected))?;
                if let Some(transaction) = transaction {
                    state.manual_transaction = transaction;
                }
                summary.index = index;
                summary.rows_affected = affected;
                summary.elapsed = Some(started.elapsed());
                Ok((summary, cached))
            }
            .await;
            let (summary, mut cached) = result.map_err(|error: Error| {
                let completed_statements = index + u32::from(error.code() == RESULT_UNREADABLE);
                error.with_statement_failure(StatementFailure {
                    failed_index: index,
                    completed_statements,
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
        state.buffered = Some(self.buffered(operation, sets));
        Ok(ExecutionStart {
            statements: summaries,
            first_batch,
            edit_target: None,
        })
    }

    async fn end_transaction(&self, id: &TransactionId, commit: bool) -> Result<()> {
        let mut state = self.idle().await?;
        self.settle_transaction(&mut state, id, commit).await
    }

    fn dispatch_transaction_state(&self) -> Result<tokio::sync::OwnedMutexGuard<State>> {
        let state = self.state.clone().try_lock_owned().map_err(|_| {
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
        if state.transaction.is_none() {
            return Err(Error::not_found(
                ErrorCode::TRANSACTION_NOT_FOUND,
                "PostgreSQL has no isolated transaction",
            ));
        }
        Ok(state)
    }

    async fn settle_transaction(
        &self,
        state: &mut State,
        id: &TransactionId,
        commit: bool,
    ) -> Result<()> {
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
        if commit {
            result.map_err(commit_error)
        } else {
            result
        }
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

    fn dispatch_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        if request.sql.len() > MAX_SQL_BYTES {
            return Err(result_limit());
        }
        if crate::script::segments(&request.sql)?.is_some_and(|statements| statements.len() > 1) {
            return Err(unsupported(
                "PostgreSQL isolated dispatch requires a single native statement",
            ));
        }
        let mut state = self.dispatch_transaction_state()?;
        let execute = ExecuteRequest {
            query_id: request.query_id,
            sql: request.sql,
            max_rows: request.max_rows,
            timeout: request.timeout,
        };
        let operation = Operation::new(&execute, QueryCancellation::new(execute.query_id));
        operation.check()?;
        *self.active() = Some(operation.clone());
        let session = self.clone();
        let task = tokio::spawn(async move {
            state.buffered = None;
            let result = session
                .start_inner(&mut state, &operation, &execute, &request.params)
                .await;
            if state.cursor.is_none() {
                session.active().take();
            }
            result
        });
        Ok(Box::pin(
            async move { task.await.map_err(|_| disconnected())? },
        ))
    }

    async fn fetch(
        &self,
        query_id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        max_rows: u32,
    ) -> Result<ResultBatch> {
        let mut state = self.state.lock().await;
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
        self.ensure_open()?;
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
                let result = self
                    .native(&operation, cursor.drain(), true, |()| true)
                    .await;
                self.active().take();
                if let Err(error) = result
                    && error.code() != ErrorCode::QUERY_CANCELLED
                {
                    return Err(error);
                }
            } else if self.closed.load(Ordering::Acquire) {
                // The request future can drop its native stream before cancellation.
                // Its physical backend still understands the original cancel token.
                let cancel = self.transport.cancel(self.peer, self.client.cancel_token());
                let _ = timeout(CLEANUP_TIMEOUT, quiet(cancel)).await;
                self.active().take();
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
            let result = self.native(&cleanup, cursor.drain(), true, |()| true).await;
            self.active().take();
            return result;
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        self.retire();
        wait_for_transport_exit(&self.connection, CLEANUP_TIMEOUT).await?;
        *self.state.lock().await = State::default();
        self.active().take();
        Ok(())
    }

    async fn abort_isolated(&self) -> bool {
        self.retire();
        self.wait_unsettled_operation_retired().await
    }

    fn retire_unsettled_operation(&self) {
        self.retire();
    }

    async fn wait_unsettled_operation_retired(&self) -> bool {
        wait_for_transport_exit(&self.connection, CLEANUP_TIMEOUT)
            .await
            .is_ok()
    }

    fn table_action_query_identity(
        &self,
        target: &sqarvo_driver_api::QueryEditTarget,
    ) -> Option<u64> {
        query_edit::table_oid(target).map(u64::from)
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

    fn dispatch_commit(&self, id: TransactionId) -> Result<CommandReply<()>> {
        let mut state = self.dispatch_transaction_state()?;
        if state.transaction.as_ref() != Some(&id) {
            return Err(Error::not_found(
                ErrorCode::TRANSACTION_NOT_FOUND,
                "PostgreSQL transaction does not exist",
            ));
        }
        let session = self.clone();
        let task =
            tokio::spawn(async move { session.settle_transaction(&mut state, &id, true).await });
        Ok(Box::pin(
            async move { task.await.map_err(|_| disconnected())? },
        ))
    }

    async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.end_transaction(transaction_id, false).await
    }
}

async fn wait_for_transport_exit(connection: &JoinHandle<()>, budget: Duration) -> Result<()> {
    timeout(budget, async {
        while !connection.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| {
        Error::new(
            ErrorCode::from_static("postgresql.close_unconfirmed"),
            sqarvo_common::ErrorCategory::Timeout,
            "PostgreSQL connection closure is unconfirmed",
        )
    })
}

fn confirmed_interrupt(error: &tokio_postgres::Error) -> bool {
    error.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED)
        && error
            .as_db_error()
            .is_some_and(|native| native.routine() == Some("ProcessInterrupts"))
}

fn batch_size(requested: Option<u32>) -> u32 {
    requested
        .filter(|rows| *rows > 0)
        .unwrap_or(DEFAULT_BATCH_ROWS)
        .min(MAX_BATCH_ROWS)
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[tokio::test]
    async fn transport_wait_timeout_keeps_the_session_unconfirmed() {
        let connection = tokio::spawn(std::future::pending::<()>());
        let error = wait_for_transport_exit(&connection, Duration::from_millis(1))
            .await
            .unwrap_err();
        assert_eq!(error.code().as_str(), "postgresql.close_unconfirmed");
        assert!(!connection.is_finished());
        connection.abort();
        wait_for_transport_exit(&connection, CLEANUP_TIMEOUT)
            .await
            .unwrap();
    }
}
