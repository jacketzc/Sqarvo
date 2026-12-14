//! Physical connection state. This module runs exclusively on the session's blocking worker.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use odbc_api::Nullable;
use odbc_api::handles::{Connection, Statement};
use odbc_api::parameter::VarWCharArray;
use sqarvo_common::{
    Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId, StatementFailure, TransactionId,
};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::table_data::{
    InsertReport, InsertRowsRequest, RowChangeCancel, RowChangeReport, RowChangeRequest,
};
use sqarvo_driver_api::{
    CatalogKind, ExecutionStart, IsolationLevel, ResultBatch, Row, SessionContext,
    StatementSummary, TransactionOptions, Value,
};
use sqarvo_sql_analysis::{Profile, Refusal, analyse, sql_server_batches};
use sqlparser::ast::{SetExpr, Statement as SqlStatement};

use crate::native::{
    Operation, StatementHandle, cancelled, check, connection_lost, invalid, limit, unsupported,
};
use crate::result::{PAGE_BYTES, bind, columns, next_row, row_bytes};
use crate::transaction::{OBSERVE_SQL, TransactionState};

const MAX_BATCH_ROWS: u32 = 512;
const MAX_CACHED_ROWS: usize = 8192;
const MAX_CACHED_BYTES: usize = 4 * PAGE_BYTES;
const MAX_RESULTS: usize = 128;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct Request {
    pub sql: String,
    pub params: Option<Vec<Value>>,
    pub max_rows: Option<u32>,
    pub timeout: Option<Duration>,
    pub discard: bool,
}

pub(super) struct Worker<'conn> {
    conn: &'conn Connection<'conn>,
    results: Option<QueryResults<'conn>>,
    pub browse: Option<crate::browse::BrowseCursor<'conn>>,
    transaction: Option<(TransactionId, i64)>,
    prior_isolation: Option<IsolationLevel>,
    terminal: VecDeque<(TransactionId, Terminal)>,
    pub retired: bool,
}

enum QueryResults<'conn> {
    Streaming(LiveCursor<'conn>),
    Buffered(Vec<Option<Cached>>),
}

struct Cached {
    rows: VecDeque<Row>,
    token: Option<String>,
}

pub(super) struct LiveCursor<'conn> {
    handle: StatementHandle<'conn>,
    pub columns: Vec<sqarvo_driver_api::ColumnMeta>,
    pending: Option<Row>,
    pub token: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Terminal {
    Committed,
    RolledBack,
    EndedOutsideSpi,
}

impl<'conn> Worker<'conn> {
    pub fn new(conn: &'conn Connection<'conn>) -> Self {
        Self {
            conn,
            results: None,
            browse: None,
            transaction: None,
            prior_isolation: None,
            terminal: VecDeque::new(),
            retired: false,
        }
    }

    pub fn has_results(&self) -> bool {
        self.results.is_some()
    }

    pub fn apply_row_changes(
        &mut self,
        operation: &Operation,
        session: SessionId,
        request: &RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<(RowChangeReport, Vec<Option<Row>>)> {
        let tracked = self.transaction.map(|(_, native)| native);
        let result = crate::row_write::apply_row_changes(
            self, self.conn, operation, tracked, session, request, cancel,
        );
        if result.is_ok() {
            operation.terminal_confirmed.store(true, Ordering::Release);
        }
        result
    }

    pub fn insert_rows(
        &mut self,
        operation: &Operation,
        session: SessionId,
        request: &InsertRowsRequest,
    ) -> Result<InsertReport> {
        let tracked = self.transaction.map(|(_, native)| native);
        let result =
            crate::row_write::insert_rows(self, self.conn, operation, tracked, session, request);
        if result.is_ok() {
            operation.terminal_confirmed.store(true, Ordering::Release);
        }
        result
    }

    pub fn query(&mut self, request: Request, operation: &Operation) -> Result<ExecutionStart> {
        self.browse = None;
        let result = self.start(request, operation);
        self.settle_query(result, operation)
    }

    fn start(&mut self, request: Request, op: &Operation) -> Result<ExecutionStart> {
        if op.cancel.is_cancelled() {
            return Err(cancelled());
        }
        // The shared splitter keeps T-SQL constructs intact and only handles client-side GO.
        let ranges = sql_server_batches(&request.sql, &AtomicBool::new(false)).map_err(
            |reason| match reason {
                Refusal::Size => script_limit(),
                _ => invalid("Invalid or empty T-SQL batch"),
            },
        )?;
        let parameterized = request.params.is_some();
        if parameterized && ranges.len() != 1 {
            return Err(unsupported(
                "Parameterized execution accepts a single native T-SQL batch",
            ));
        }
        let mut params = request.params.map(bind).transpose()?;
        let seconds = timeout_seconds(request.timeout)?;
        let started = Instant::now();
        if !request.discard && ranges.len() == 1 && can_stream(&request.sql[ranges[0].clone()]) {
            let sql = &request.sql[ranges[0].clone()];
            let mut handle = StatementHandle::new(self.conn, seconds)?;
            handle.execute(op, sql, params.take())?;
            let cols = columns(&mut handle)?;
            if cols.is_empty() {
                // A session setting such as NOEXEC can suppress the SELECT result.
                return self.collect_started(handle, sql, started, request.max_rows, op);
            }
            let mut cursor = LiveCursor {
                handle,
                columns: cols,
                pending: None,
                token: None,
            };
            let first = cursor.read(op, request.max_rows)?;
            let summary = summary(0, sql, cursor.columns.clone(), None, started);
            if first.has_more {
                self.results = Some(QueryResults::Streaming(cursor));
            }
            return Ok(ExecutionStart::single(summary, Some(first)));
        }
        let mut collector = Collector::default();
        for (index, range) in (0_u32..).zip(ranges) {
            let sql = &request.sql[range];
            let started = Instant::now();
            let result = (|| {
                let mut handle = StatementHandle::new(self.conn, seconds)?;
                handle.execute(op, sql, params.take())?;
                if request.discard {
                    while handle.more(op)? {}
                    Ok(())
                } else {
                    collector.collect(handle, sql, started, op)
                }
            })();
            result.map_err(|err| {
                if index == 0 && err.code() == ErrorCode::QUERY_CANCELLED {
                    err
                } else {
                    // Only client-side GO boundaries are known if a native batch fails.
                    err.with_statement_failure(StatementFailure {
                        failed_index: index,
                        completed_statements: index,
                    })
                }
            })?;
        }
        if request.discard {
            return Ok(ExecutionStart::script_complete());
        }
        Ok(self.save(collector, request.max_rows))
    }

    fn collect_started(
        &mut self,
        handle: StatementHandle<'_>,
        sql: &str,
        started: Instant,
        rows: Option<u32>,
        op: &Operation,
    ) -> Result<ExecutionStart> {
        let mut collector = Collector::default();
        collector.collect(handle, sql, started, op)?;
        Ok(self.save(collector, rows))
    }

    fn save(&mut self, mut collector: Collector, rows: Option<u32>) -> ExecutionStart {
        let first_batch = collector
            .results
            .iter_mut()
            .enumerate()
            .find_map(|(index, cached)| {
                let slot = cached.as_mut()?;
                let batch = slot.read(u32::try_from(index).ok()?, rows);
                if !batch.has_more {
                    *cached = None;
                }
                Some(batch)
            });
        if collector.results.iter().any(Option::is_some) {
            self.results = Some(QueryResults::Buffered(collector.results));
        }
        ExecutionStart {
            statements: collector.summaries,
            first_batch,
            edit_target: None,
        }
    }

    pub fn fetch(
        &mut self,
        index: u32,
        token: Option<&str>,
        rows: u32,
        op: &Operation,
    ) -> Result<ResultBatch> {
        let result = self.read(index, token, rows, op);
        // A malformed continuation leaves the original cursor available.
        if result.as_ref().is_err_and(|err| {
            err.code() == ErrorCode::CONFIG_INVALID || err.code() == ErrorCode::QUERY_NOT_FOUND
        }) {
            return result;
        }
        self.settle_query(result, op)
    }

    fn read(
        &mut self,
        index: u32,
        token: Option<&str>,
        rows: u32,
        op: &Operation,
    ) -> Result<ResultBatch> {
        if op.cancel.is_cancelled() {
            return Err(cancelled());
        }
        let result = match self.results.as_mut().ok_or_else(missing_result)? {
            QueryResults::Streaming(cursor) => {
                if index != 0 {
                    return Err(missing_result());
                }
                check_token(cursor.token.as_deref(), token)?;
                cursor.read(op, Some(rows))?
            }
            QueryResults::Buffered(sets) => {
                let slot = sets.get_mut(index as usize).ok_or_else(missing_result)?;
                let cached = slot.as_mut().ok_or_else(missing_result)?;
                check_token(cached.token.as_deref(), token)?;
                let result = cached.read(index, Some(rows));
                if !result.has_more {
                    *slot = None;
                }
                if sets.iter().any(Option::is_some) {
                    return Ok(result);
                }
                result
            }
        };
        if !result.has_more {
            self.results = None;
        }
        Ok(result)
    }

    fn settle_query<T>(&mut self, result: Result<T>, op: &Operation) -> Result<T> {
        let acknowledged = op.native_ack.load(Ordering::Acquire);
        let uncertain = op.interrupted.load(Ordering::Acquire) && !acknowledged;
        self.retired |= uncertain
            || result.as_ref().is_err_and(|error| {
                connection_lost(error) || error.category() == ErrorCategory::Timeout
            });
        let result = if uncertain {
            Err(Error::new(
                ErrorCode::from_static("sqlserver.outcome_unknown"),
                ErrorCategory::Unavailable,
                "SQL Server did not confirm the cancelled operation",
            ))
        } else if op.cancel.is_cancelled() && self.results.is_some() {
            Err(cancelled())
        } else {
            result
        };
        if result.is_err() {
            self.results = None;
        }
        let tracks_transaction = self.transaction.is_some();
        if !matches!(self.results, Some(QueryResults::Streaming(_)))
            && (tracks_transaction || self.prior_isolation.is_some() || acknowledged)
            && !self.retired
        {
            // A failed recovery probe retires the session. It cannot undo an acknowledged cancel.
            let _ = self.reconcile_after_read();
        }
        if self.retired && self.transaction.is_some() {
            return Err(outcome_unknown());
        }
        result
    }

    pub fn close_query(&mut self) {
        // An idle streaming cursor is known to belong to a standalone SELECT. Freeing its
        // statement abandons unread rows. Buffered batches already reached SQL_NO_DATA.
        self.results = None;
    }

    pub fn read_internal(
        &self,
        op: &Operation,
        sql: &str,
        params: Vec<Value>,
        max_rows: usize,
    ) -> Result<Vec<Row>> {
        let mut stmt = StatementHandle::new(self.conn, 5)?;
        stmt.execute(
            op,
            sql,
            (!params.is_empty()).then(|| bind(params)).transpose()?,
        )?;
        let cols = loop {
            let cols = columns(&mut stmt)?;
            if !cols.is_empty() {
                break cols;
            }
            if !stmt.more(op)? {
                return Err(Error::internal(
                    "SQL Server internal query returned no columns",
                ));
            }
        };
        let mut rows = Vec::new();
        let mut bytes = 0;
        while let Some(row) = next_row(&mut stmt, op, &cols)? {
            bytes += row_bytes(&row);
            if rows.len() >= max_rows || bytes > PAGE_BYTES {
                return Err(limit());
            }
            rows.push(row);
        }
        while stmt.more(op)? {
            if check(stmt.stmt.num_result_cols(), &stmt.stmt)? != 0 {
                return Err(Error::internal(
                    "Unexpected extra row set from an internal SQL Server query",
                ));
            }
        }
        Ok(rows)
    }

    pub fn open_browse(
        &self,
        op: &Operation,
        sql: &str,
        values: Vec<Value>,
    ) -> Result<LiveCursor<'conn>> {
        let mut handle = StatementHandle::new(self.conn, 5)?;
        handle.execute(
            op,
            sql,
            (!values.is_empty()).then(|| bind(values)).transpose()?,
        )?;
        let columns = columns(&mut handle)?;
        if columns.is_empty() {
            return Err(unexpected());
        }
        Ok(LiveCursor {
            handle,
            columns,
            pending: None,
            token: None,
        })
    }

    pub fn reconcile_after_read(&mut self) -> Result<()> {
        if let Ok((_, native_id)) = self.observe(&internal_operation()) {
            self.reconcile(native_id);
            if native_id.is_none() {
                self.restore_isolation()?;
            }
            Ok(())
        } else {
            self.retired = true;
            Err(outcome_unknown())
        }
    }

    fn action(&self, op: &Operation, sql: &str) -> Result<()> {
        let mut stmt = StatementHandle::new(self.conn, 5)?;
        stmt.execute(op, sql, None)?;
        while stmt.more(op)? {}
        Ok(())
    }

    fn read_control_row<T>(
        &self,
        op: &Operation,
        sql: &str,
        width: i16,
        decode: impl FnOnce(&mut StatementHandle<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut stmt = StatementHandle::new(self.conn, 5)?;
        stmt.execute(op, sql, None)?;
        let observed_width = check(stmt.stmt.num_result_cols(), &stmt.stmt)?;
        if observed_width != width {
            return Err(Error::internal(format!(
                "SQL Server control response has {observed_width} columns, expected {width}"
            )));
        }
        if !stmt.fetch(op)? {
            return Err(Error::internal("SQL Server control response has no row"));
        }
        // Control queries have a fixed shape. Fetch their known ODBC C types directly.
        let row = decode(&mut stmt)?;
        if stmt.fetch(op)? || stmt.more(op)? {
            return Err(Error::internal(
                "SQL Server control response has additional results",
            ));
        }
        Ok(row)
    }

    pub fn product_version(&self) -> Result<String> {
        let op = internal_operation();
        self.read_control_row(
            &op,
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))",
            1,
            |stmt| {
                control_text(stmt, &op, 1)?
                    .filter(|value| !value.is_empty())
                    .ok_or_else(unexpected)
            },
        )
    }

    fn observe(&self, op: &Operation) -> Result<(TransactionState, Option<i64>)> {
        // Outside an explicit transaction, the probe's own statement can have a native ID.
        let sql =
            format!("{OBSERVE_SQL}, CASE WHEN @@TRANCOUNT > 0 THEN CURRENT_TRANSACTION_ID() END");
        self.read_control_row(op, &sql, 3, |stmt| {
            let state = control_int(stmt, op, 1)?.ok_or_else(unexpected)?;
            let depth = control_int(stmt, op, 2)?.ok_or_else(unexpected)?;
            let native_id = control_int(stmt, op, 3)?;
            let decoded = TransactionState::from_odbc_observation(
                i16::try_from(state).map_err(|_| unexpected())?,
                i32::try_from(depth).map_err(|_| unexpected())?,
            )?;
            if (decoded == TransactionState::Inactive) != native_id.is_none() {
                return Err(outcome_unknown());
            }
            Ok((decoded, native_id))
        })
    }

    fn reconcile(&mut self, native_id: Option<i64>) {
        if self
            .transaction
            .is_some_and(|(_, tracked)| Some(tracked) != native_id)
        {
            self.record_terminal(Terminal::EndedOutsideSpi);
        }
    }

    fn set_isolation(&self, op: &Operation, level: IsolationLevel) -> Result<()> {
        let sql = match level {
            IsolationLevel::ReadUncommitted => "SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED",
            IsolationLevel::ReadCommitted => "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
            IsolationLevel::RepeatableRead => "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            IsolationLevel::Serializable => "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            IsolationLevel::Snapshot => "SET TRANSACTION ISOLATION LEVEL SNAPSHOT",
            IsolationLevel::Unspecified => return Err(unexpected()),
        };
        self.action(op, sql)
    }

    fn current_isolation(&self, op: &Operation) -> Result<IsolationLevel> {
        self.read_control_row(
            op,
            "SELECT transaction_isolation_level FROM sys.dm_exec_sessions WHERE session_id = @@SPID",
            1,
            |stmt| match control_int(stmt, op, 1)? {
                Some(1) => Ok(IsolationLevel::ReadUncommitted),
                Some(2) => Ok(IsolationLevel::ReadCommitted),
                Some(3) => Ok(IsolationLevel::RepeatableRead),
                Some(4) => Ok(IsolationLevel::Serializable),
                Some(5) => Ok(IsolationLevel::Snapshot),
                _ => Err(unexpected()),
            },
        )
    }

    fn restore_isolation(&mut self) -> Result<()> {
        if let Some(level) = self.prior_isolation.take() {
            let result = self.set_isolation(&internal_operation(), level);
            self.retired |= result.is_err();
            result?;
        }
        Ok(())
    }

    pub fn context(&self, op: &Operation) -> Result<SessionContext> {
        self.read_control_row(op, "SELECT DB_NAME(), @@TRANCOUNT", 2, |stmt| {
            let default_catalog = control_text(stmt, op, 1)?;
            let depth = control_int(stmt, op, 2)?.ok_or_else(unexpected)?;
            Ok(SessionContext {
                default_catalog,
                catalog_kind: CatalogKind::Database,
                sql_mode: None,
                transaction_open: Some(depth > 0),
            })
        })
    }

    pub fn use_catalog(&self, op: &Operation, catalog: &str) -> Result<()> {
        let target = identifier(catalog)?;
        if self.observe(op)?.0 != TransactionState::Inactive {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "Cannot switch SQL Server databases during a transaction",
            ));
        }
        self.action(op, &format!("USE {target}"))
    }

    pub fn begin(&mut self, op: &Operation, options: TransactionOptions) -> Result<TransactionId> {
        if options.read_only {
            return Err(unsupported(
                "SQL Server does not support read-only transaction mode",
            ));
        }
        if self.observe(op)?.0 != TransactionState::Inactive {
            return Err(Error::already_exists(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "SQL Server already has an open transaction",
            ));
        }
        self.record_terminal(Terminal::EndedOutsideSpi);
        self.restore_isolation()?;
        let flags = self.read_control_row(op, "SELECT @@OPTIONS", 1, |stmt| {
            control_int(stmt, op, 1)?.ok_or_else(unexpected)
        })?;
        if flags & 2 != 0 {
            return Err(unsupported(
                "Explicit SQL Server transactions require IMPLICIT_TRANSACTIONS OFF",
            ));
        }
        if options.isolation != IsolationLevel::Unspecified {
            let prior = self.current_isolation(op)?;
            if prior != options.isolation {
                self.prior_isolation = Some(prior);
                if let Err(error) = self.set_isolation(op, options.isolation) {
                    let _ = self.restore_isolation();
                    return Err(error);
                }
            }
        }
        let result = self.action(op, "BEGIN TRANSACTION");
        match (result, self.observe(op)) {
            (Ok(()), Ok((TransactionState::Committable { depth }, Some(native_id))))
                if depth.get() == 1 =>
            {
                let id = TransactionId::new();
                self.transaction = Some((id, native_id));
                Ok(id)
            }
            (Err(error), Ok((TransactionState::Inactive, None))) => {
                let _ = self.restore_isolation();
                Err(error)
            }
            _ => {
                self.retired = true;
                Err(outcome_unknown())
            }
        }
    }

    pub fn finish(&mut self, op: &Operation, id: TransactionId, commit: bool) -> Result<()> {
        let expected = if commit {
            Terminal::Committed
        } else {
            Terminal::RolledBack
        };
        if let Some((_, outcome)) = self.terminal.iter().find(|(known, _)| *known == id) {
            return if *outcome == Terminal::EndedOutsideSpi && commit {
                Err(transaction_failed(
                    "SQL Server ended the transaction outside the commit request",
                ))
            } else {
                Ok(())
            };
        }
        let (state, native_id) = self.observe(op)?;
        let owned = self
            .transaction
            .is_some_and(|(known, tracked)| known == id && Some(tracked) == native_id);
        let previously_owned = self.transaction.is_some_and(|(known, _)| known == id);
        self.reconcile(native_id);
        if !owned {
            if native_id.is_none() {
                let _ = self.restore_isolation();
            }
            return if previously_owned && commit {
                Err(transaction_failed(
                    "SQL Server ended the transaction outside the commit request",
                ))
            } else if state == TransactionState::Inactive || previously_owned {
                Ok(())
            } else {
                Err(Error::not_found(
                    ErrorCode::TRANSACTION_NOT_FOUND,
                    "SQL Server transaction is not active",
                ))
            };
        }
        match state {
            TransactionState::RollbackOnly { .. } if commit => {
                return Err(transaction_failed(
                    "SQL Server transaction is rollback-only",
                ));
            }
            TransactionState::Committable { depth } if commit && depth.get() != 1 => {
                return Err(transaction_failed(
                    "SQL Server transaction has nested scopes",
                ));
            }
            _ => {}
        }
        let sql = if commit {
            "COMMIT TRANSACTION"
        } else {
            "ROLLBACK TRANSACTION"
        };
        let result = self.action(op, sql);
        if result.as_ref().is_err_and(connection_lost) {
            self.retired = true;
            return Err(outcome_unknown());
        }
        match self.observe(op) {
            Ok((TransactionState::Inactive, None)) if result.is_ok() => {
                self.record_terminal(expected);
                op.terminal_confirmed.store(true, Ordering::Release);
                // The receipt is confirmed. Failure to restore the session setting retires
                // the connection and cannot change that transaction outcome.
                let _ = self.restore_isolation();
                Ok(())
            }
            Ok((TransactionState::Inactive, None)) => {
                self.record_terminal(Terminal::EndedOutsideSpi);
                let _ = self.restore_isolation();
                Err(outcome_unknown())
            }
            Ok(_) => result
                .and_then(|()| Err(transaction_failed("SQL Server transaction remained open"))),
            Err(_) => {
                self.retired = true;
                Err(outcome_unknown())
            }
        }
    }

    fn record_terminal(&mut self, outcome: Terminal) {
        if let Some((id, _)) = self.transaction.take() {
            if self.terminal.len() == 32 {
                self.terminal.pop_front();
            }
            self.terminal.push_back((id, outcome));
        }
    }

    pub fn shutdown(mut self) {
        self.close_query();
        self.browse = None;
        if !self.retired {
            let _ = self.action(
                &internal_operation(),
                "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
            );
        }
    }
}

fn control_int(stmt: &mut StatementHandle<'_>, op: &Operation, index: u16) -> Result<Option<i64>> {
    let mut value = Nullable::<i64>::null();
    if stmt.get(op, index, &mut value)? {
        return Err(Error::internal(
            "SQL Server integer control field was truncated",
        ));
    }
    Ok(value.into_opt())
}

fn control_text(
    stmt: &mut StatementHandle<'_>,
    op: &Operation,
    index: u16,
) -> Result<Option<String>> {
    let mut value = VarWCharArray::<129>::NULL;
    if stmt.get(op, index, &mut value)? || !value.is_complete() {
        return Err(unexpected());
    }
    value
        .as_slice()
        .map(String::from_utf16)
        .transpose()
        .map_err(|_| unexpected())
}

pub(super) fn internal_operation() -> Operation {
    Operation::new(QueryCancellation::new(QueryId::new()))
}

pub(super) fn int(value: &Value) -> Result<i64> {
    match value {
        Value::Int(value) => Ok(*value),
        Value::UInt(value) => i64::try_from(*value).map_err(|_| unexpected()),
        _ => Err(unexpected()),
    }
}

pub(super) fn as_text(value: &Value) -> Result<&str> {
    if let Value::Text(value) = value {
        Ok(value)
    } else {
        Err(unexpected())
    }
}

pub(super) fn identifier(name: &str) -> Result<String> {
    if name.is_empty() || name.encode_utf16().count() > 128 || name.contains('\0') {
        return Err(invalid("Invalid SQL Server identifier"));
    }
    Ok(format!("[{}]", name.replace(']', "]]")))
}

pub(super) fn unexpected() -> Error {
    Error::internal("Unexpected SQL Server result structure")
}

fn transaction_failed(message: &'static str) -> Error {
    Error::failed_precondition(ErrorCode::TRANSACTION_FAILED, message)
}

pub(super) fn outcome_unknown() -> Error {
    Error::new(
        ErrorCode::TRANSACTION_FAILED,
        ErrorCategory::Unavailable,
        "SQL Server transaction outcome could not be confirmed",
    )
}

fn timeout_seconds(timeout: Option<Duration>) -> Result<usize> {
    let timeout = timeout.unwrap_or(DEFAULT_TIMEOUT);
    if timeout.is_zero() || timeout > MAX_TIMEOUT {
        return Err(invalid(
            "SQL Server statement timeout must be positive and at most 120 seconds",
        ));
    }
    let seconds = timeout.as_secs() + u64::from(timeout.subsec_nanos() != 0);
    usize::try_from(seconds).map_err(|_| limit())
}

fn can_stream(sql: &str) -> bool {
    let Ok((_, statements)) = analyse(sql, Profile::SqlServer, &AtomicBool::new(false)) else {
        return false;
    };
    let [(_, SqlStatement::Query(query))] = statements.as_slice() else {
        return false;
    };
    only_select(&query.body)
}

// SELECT INTO has a write receipt. T-SQL control flow and procedures may produce
// multiple result frames, so their batches are settled before returning summaries.
fn only_select(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(select) => select.into.is_none(),
        SetExpr::Query(query) => only_select(&query.body),
        SetExpr::SetOperation { left, right, .. } => only_select(left) && only_select(right),
        _ => false,
    }
}

fn script_limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::QUERY_SCRIPT_TOO_LARGE,
        "SQL Server batch exceeds the interactive script budget",
    )
}

pub(super) fn missing_result() -> Error {
    Error::not_found(
        ErrorCode::QUERY_NOT_FOUND,
        "SQL Server result is no longer available",
    )
}

fn check_token(expected: Option<&str>, supplied: Option<&str>) -> Result<()> {
    if expected == supplied {
        Ok(())
    } else {
        Err(invalid("Invalid SQL Server result continuation"))
    }
}

fn batch(index: u32, rows: Vec<Row>, has_more: bool, token: &mut Option<String>) -> ResultBatch {
    *token = has_more.then(|| uuid::Uuid::new_v4().to_string());
    ResultBatch {
        statement_index: index,
        rows,
        has_more,
        next_cursor: token.clone(),
    }
}

fn row_count(rows: Option<u32>) -> usize {
    rows.unwrap_or(128).clamp(1, MAX_BATCH_ROWS) as usize
}

impl LiveCursor<'_> {
    pub fn read(&mut self, op: &Operation, rows: Option<u32>) -> Result<ResultBatch> {
        let mut rows_out = Vec::new();
        let mut bytes = 0;
        let count = row_count(rows);
        loop {
            let next = match self.pending.take() {
                Some(row) => Some(row),
                None => next_row(&mut self.handle, op, &self.columns)?,
            };
            let Some(row) = next else { break };
            bytes += row_bytes(&row);
            if rows_out.len() == count || bytes > PAGE_BYTES {
                self.pending = Some(row);
                return Ok(batch(0, rows_out, true, &mut self.token));
            }
            rows_out.push(row);
        }
        let mut extra = false;
        // FETCH NO_DATA ends the current rowset. SQLMoreResults confirms the actual batch
        // terminal and surfaces late SQL errors, including after the last full page.
        while self.handle.more(op)? {
            extra = true;
        }
        if extra {
            return Err(unsupported(
                "SQL Server returned extra native results for a standalone SELECT",
            ));
        }
        Ok(batch(0, rows_out, false, &mut self.token))
    }
}

impl Cached {
    fn read(&mut self, index: u32, rows: Option<u32>) -> ResultBatch {
        let mut out = Vec::new();
        let mut bytes = 0;
        while out.len() < row_count(rows) {
            let Some(next) = self.rows.front() else { break };
            bytes += row_bytes(next);
            if bytes > PAGE_BYTES {
                break;
            }
            if let Some(row) = self.rows.pop_front() {
                out.push(row);
            }
        }
        batch(index, out, !self.rows.is_empty(), &mut self.token)
    }
}

#[derive(Default)]
struct Collector {
    summaries: Vec<StatementSummary>,
    results: Vec<Option<Cached>>,
    rows: usize,
    bytes: usize,
}

impl Collector {
    fn collect(
        &mut self,
        mut handle: StatementHandle<'_>,
        sql: &str,
        started: Instant,
        op: &Operation,
    ) -> Result<()> {
        let mut exceeded = false;
        loop {
            if self.summaries.len() == MAX_RESULTS {
                exceeded = true;
            }
            if !exceeded {
                let cols = columns(&mut handle)?;
                let index = u32::try_from(self.summaries.len()).map_err(|_| script_limit())?;
                let mut cached = None;
                let affected = if cols.is_empty() {
                    u64::try_from(check(handle.stmt.row_count(), &handle.stmt)?).ok()
                } else {
                    let mut rows = VecDeque::new();
                    while let Some(row) = next_row(&mut handle, op, &cols)? {
                        self.rows += 1;
                        self.bytes += row_bytes(&row);
                        if self.rows > MAX_CACHED_ROWS || self.bytes > MAX_CACHED_BYTES {
                            exceeded = true;
                            break;
                        }
                        rows.push_back(row);
                    }
                    cached = Some(Cached { rows, token: None });
                    None
                };
                if !exceeded {
                    self.summaries
                        .push(summary(index, sql, cols, affected, started));
                    self.results.push(cached);
                }
            }
            if !handle.more(op)? {
                break;
            }
        }
        if exceeded {
            Err(script_limit())
        } else {
            Ok(())
        }
    }
}

fn summary(
    index: u32,
    sql: &str,
    columns: Vec<sqarvo_driver_api::ColumnMeta>,
    rows_affected: Option<u64>,
    started: Instant,
) -> StatementSummary {
    StatementSummary {
        index,
        sql_preview: sqarvo_driver_api::driver::sql_preview(sql),
        has_result_set: !columns.is_empty(),
        columns,
        rows_affected,
        elapsed: Some(started.elapsed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_standalone_select_but_preserves_native_batches() {
        assert!(can_stream("WITH q AS (SELECT 1 AS n) SELECT n FROM q;"));
        assert!(can_stream("SELECT N'; GO' UNION ALL SELECT N'ok'"));
        for sql in [
            "SELECT 1; SELECT 2",
            "SELECT 1 AS n INTO #tmp",
            "EXEC dbo.test",
            "WAITFOR DELAY '00:00:01'; SELECT 1",
        ] {
            assert!(!can_stream(sql), "{sql}");
        }
    }
}
