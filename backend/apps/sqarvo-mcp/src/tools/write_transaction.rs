//! Transaction executor for a checked DML statement on a disposable MCP session.

use std::future::Future;
use std::time::Duration;

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result, TransactionId};
use sqarvo_connection::{SessionHandle, TransactionStatus};
use sqarvo_driver_api::{
    ExecutionStart, IsolationLevel, ParameterizedExecuteRequest, TransactionOptions,
};
use sqarvo_query_engine::QueryRegistry;
use tokio::time::Instant;

use crate::policy::write::{WritePlan, check_generated_sql, prepare_sql};

use super::postgresql_write::{self, Purpose};

/// Separate budget for resolving a transaction after DML has stopped.
pub(crate) const TERMINAL_BUDGET: Duration = Duration::from_secs(5);

/// Outcome retained for write audit and response handling.
pub enum TransactionOutcome {
    /// DML was never dispatched, even if BEGIN was sent.
    NotStarted(Error),
    /// The database acknowledged commit; the value is the direct DML count.
    Committed(u64),
    /// The database acknowledged rollback; the optional count is from the reverted statement.
    RolledBack {
        /// Direct DML count, when available.
        affected: Option<u64>,
        /// Error that prevented commit.
        error: Error,
    },
    /// Commit was issued, but its outcome could not be established.
    CommitUnknown,
    /// Rollback failed, so the disposable connection must be closed.
    RollbackUnconfirmed {
        /// Direct DML count, when available.
        affected: Option<u64>,
        /// Error that prevented commit.
        error: Error,
    },
}

/// Execute checked DML once, with target and audit hooks inside the transaction.
///
/// Call this only on the disposable session owned by `AccessService::run_write`.
/// `preflight` must validate the database target, privileges, schema, and predicate scope.
/// `before_commit` must persist the pre-commit audit entry. The outer owner must audit the
/// returned outcome and disconnect the session before returning its concurrency permit.
pub async fn execute(
    handle: &SessionHandle,
    queries: &QueryRegistry,
    plan: &WritePlan,
    timeout: Duration,
    cancelled: impl Future<Output = ()>,
    preflight: impl AsyncFnOnce(&SessionHandle, &WritePlan, QueryId) -> Result<Option<u64>>,
    before_commit: impl AsyncFnOnce(u64) -> Result<()>,
) -> TransactionOutcome {
    if handle.summary().driver_id.as_str() == "postgresql" {
        return TransactionOutcome::NotStarted(postgresql_policy_required());
    }
    execute_inner(
        handle,
        queries,
        plan,
        timeout,
        cancelled,
        async |handle, plan, query_id, _| preflight(handle, plan, query_id).await,
        before_commit,
        || None::<std::future::Ready<Result<()>>>,
    )
    .await
}

/// When authorization is configured, hold its policy guard only through worker enqueue.
#[allow(clippy::too_many_arguments)] // Keep the driver's execution context and the distinct hooks explicit.
pub(super) async fn execute_inner<Policy, Authorization: Future<Output = Result<Policy>>>(
    handle: &SessionHandle,
    queries: &QueryRegistry,
    plan: &WritePlan,
    timeout: Duration,
    cancelled: impl Future<Output = ()>,
    preflight: impl AsyncFnOnce(&SessionHandle, &WritePlan, QueryId, Option<u64>) -> Result<Option<u64>>,
    before_commit: impl AsyncFnOnce(u64) -> Result<()>,
    authorize: impl Fn() -> Option<Authorization>,
) -> TransactionOutcome {
    let deadline = Instant::now() + timeout;
    let statement = match select_statement(handle, plan, None) {
        Ok(statement) => statement,
        Err(error) => return TransactionOutcome::NotStarted(error),
    };
    tokio::pin!(cancelled);
    let transaction = match begin(handle, false, deadline, &mut cancelled).await {
        Ok(transaction) => transaction.transaction_id,
        Err(error) => return TransactionOutcome::NotStarted(error),
    };

    let mut affected = None;
    let result = async {
        let count = execute_statement_inner(
            handle,
            queries,
            plan,
            statement,
            deadline,
            cancelled.as_mut(),
            preflight,
            &mut affected,
            authorize().map(|authorize| (transaction, authorize)),
        )
        .await?;
        tokio::select! {
            biased;
            () = &mut cancelled => Err(cancelled_error()),
            () = tokio::time::sleep_until(deadline) => Err(timeout_error()),
            result = async {
                before_commit(count).await?;
                let policy = match authorize() {
                    Some(authorize) => Some(authorize.await?),
                    None => None,
                };
                Ok((count, policy))
            } => result,
        }
    }
    .await;

    let error = match result {
        Ok((count, policy)) => match commit_once(handle, transaction, policy).await {
            Ok(true) => return TransactionOutcome::Committed(count),
            Ok(false) => return TransactionOutcome::CommitUnknown,
            Err(error) => error,
        },
        Err(error) => error,
    };
    if finish(
        handle,
        handle.rollback_isolated_transaction(&transaction),
        TERMINAL_BUDGET,
    )
    .await
    {
        TransactionOutcome::RolledBack { affected, error }
    } else {
        TransactionOutcome::RollbackUnconfirmed { affected, error }
    }
}

// A failed enqueue leaves the transaction open for rollback. After a successful enqueue,
// a missing or unsuccessful acknowledgement retains the existing unknown-commit outcome.
pub(super) async fn commit_once<Policy>(
    handle: &SessionHandle,
    transaction: TransactionId,
    policy: Option<Policy>,
) -> Result<bool> {
    let confirmed = if let Some(policy) = policy {
        let dispatch = handle.dispatch_commit(transaction);
        drop(policy);
        finish(handle, dispatch?, TERMINAL_BUDGET).await
    } else {
        finish(
            handle,
            handle.commit_transaction(&transaction),
            TERMINAL_BUDGET,
        )
        .await
    };
    if !confirmed && handle.summary().driver_id.as_str() == "postgresql" {
        // A subsequent disconnect must not send another command on this transport.
        let _ = tokio::time::timeout(TERMINAL_BUDGET, handle.abort_isolated()).await;
    }
    Ok(confirmed)
}

/// Exercise the legacy statement route in tests.
#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Keep the statement budget and driver context explicit.
pub(super) async fn execute_statement(
    handle: &SessionHandle,
    queries: &QueryRegistry,
    plan: &WritePlan,
    statement: (String, Vec<sqarvo_driver_api::Value>),
    deadline: Instant,
    cancelled: std::pin::Pin<&mut impl Future<Output = ()>>,
    preflight: impl AsyncFnOnce(&SessionHandle, &WritePlan, QueryId) -> Result<Option<u64>>,
    affected: &mut Option<u64>,
) -> Result<u64> {
    execute_statement_inner(
        handle,
        queries,
        plan,
        PreparedStatement::Legacy(statement.0, statement.1),
        deadline,
        cancelled,
        async |handle, plan, query_id, _| preflight(handle, plan, query_id).await,
        affected,
        None::<(TransactionId, std::future::Ready<Result<()>>)>,
    )
    .await
}

#[allow(clippy::too_many_arguments)] // Keep the statement budget and driver context explicit.
pub(super) async fn execute_statement_inner<Policy>(
    handle: &SessionHandle,
    queries: &QueryRegistry,
    plan: &WritePlan,
    statement: PreparedStatement,
    deadline: Instant,
    mut cancelled: std::pin::Pin<&mut impl Future<Output = ()>>,
    preflight: impl AsyncFnOnce(&SessionHandle, &WritePlan, QueryId, Option<u64>) -> Result<Option<u64>>,
    affected: &mut Option<u64>,
    authorization: Option<(TransactionId, impl Future<Output = Result<Policy>>)>,
) -> Result<u64> {
    let session = handle.summary();
    let mysql = session.driver_id.as_str() == "mysql";
    if matches!(statement, PreparedStatement::PostgreSql(_)) && authorization.is_none() {
        return Err(postgresql_policy_required());
    }
    let query_id = queries.register(session.session_id)?;
    let prepared = tokio::select! {
        biased;
        () = cancelled.as_mut() => Err(cancelled_error()),
        () = tokio::time::sleep_until(deadline) => Err(timeout_error()),
        result = async {
            if mysql {
                super::mysql::require_observable_write_diagnostics(handle, query_id).await?;
            }
            let (sql, params, native_rows) = match statement {
                PreparedStatement::Legacy(sql, params) => (sql, params, None),
                PreparedStatement::PostgreSql(expected_schema) => {
                    let (sql, params, rows) = postgresql_write::inspect(
                        handle, plan, &plan.database, expected_schema, Purpose::Execute, query_id, deadline
                    ).await?.into_statement()?;
                    (sql, params, Some(rows))
                }
            };
            let verified = preflight(handle, plan, query_id, native_rows).await?;
            Ok((sql, params, native_rows, native_rows.or(verified)))
        } => result,
    };
    let _ = queries.complete(&query_id);
    let (sql, params, native_rows, expected) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            cancel_query(handle, &query_id).await;
            return Err(error);
        }
    };
    let policy = if let Some((transaction, authorize)) = authorization {
        let lock = tokio::select! {
            biased;
            () = cancelled.as_mut() => return Err(cancelled_error()),
            () = tokio::time::sleep_until(deadline) => return Err(timeout_error()),
            result = authorize => result?,
        };
        Some((transaction, lock))
    } else {
        None
    };
    let query_id = queries.register(session.session_id)?;
    let request = ParameterizedExecuteRequest {
        query_id,
        sql,
        params,
        max_rows: None,
        timeout: native_rows.map(|_| deadline.saturating_duration_since(Instant::now())),
    };
    let result = tokio::select! {
        biased;
        () = cancelled.as_mut() => Err(cancelled_error()),
        () = tokio::time::sleep_until(deadline) => Err(timeout_error()),
        result = async {
            let start = if let Some((transaction, lock)) = policy {
                let dispatch = handle.dispatch_parameterized(&transaction, request);
                drop(lock);
                dispatch?.await
            } else {
                handle.execute_parameterized(request).await
            }?;
            let count = affected_rows(handle, query_id, &start).await?;
            *affected = Some(count);
            if let Some(expected) = native_rows {
                postgresql_write::verify_dml(&start, expected)?;
            }
            if mysql {
                super::mysql::require_clean_write_diagnostics(handle, query_id).await?;
            }
            Ok::<_, Error>(count)
        } => Ok(result),
    };
    let _ = queries.complete(&query_id);
    let count = match result {
        Ok(result) => result?,
        Err(error) => {
            cancel_query(handle, &query_id).await;
            return Err(error);
        }
    };
    if count > plan.action.max_rows() as u64 {
        return Err(Error::resource_exhausted(
            ErrorCode::MCP_INVALID_ARGUMENT,
            "The affected row count exceeds the write limit",
        ));
    }
    if expected.is_some_and(|expected| expected != count) {
        return Err(Error::failed_precondition(
            ErrorCode::MCP_INVALID_ARGUMENT,
            "The affected row count differs from the count verified within the transaction",
        ));
    }
    Ok(count)
}

async fn affected_rows(handle: &SessionHandle, id: QueryId, start: &ExecutionStart) -> Result<u64> {
    let [statement] = start.statements.as_slice() else {
        return Err(Error::internal(
            "The driver did not return a single write summary",
        ));
    };
    if statement.index != 0 || statement.has_result_set || start.first_batch.is_some() {
        let _ = handle.close_query(&id).await;
        return Err(Error::internal(
            "The write unexpectedly returned a result set",
        ));
    }
    statement
        .rows_affected
        .ok_or_else(|| Error::internal("The driver did not return the affected row count"))
}

pub(super) enum PreparedStatement {
    Legacy(String, Vec<sqarvo_driver_api::Value>),
    PostgreSql(Option<postgresql_write::SchemaOid>),
}

pub(super) fn transaction_options(handle: &SessionHandle, read_only: bool) -> TransactionOptions {
    if handle.summary().driver_id.as_str() == "postgresql" {
        let purpose = if read_only {
            Purpose::Preview
        } else {
            Purpose::Execute
        };
        purpose.transaction_options()
    } else {
        TransactionOptions {
            isolation: IsolationLevel::Serializable,
            read_only,
        }
    }
}

pub(super) async fn cancel_query(handle: &SessionHandle, id: &QueryId) {
    let settled = finish(handle, handle.cancel(id), TERMINAL_BUDGET).await;
    if !settled && handle.summary().driver_id.as_str() == "postgresql" {
        let _ = tokio::time::timeout(TERMINAL_BUDGET, handle.abort_isolated()).await;
    }
}

/// Begin a transaction without letting an unacknowledged BEGIN proceed to DML.
pub(super) async fn begin(
    handle: &SessionHandle,
    read_only: bool,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
) -> Result<TransactionStatus> {
    let error = tokio::select! {
        biased;
        () = cancelled => cancelled_error(),
        () = tokio::time::sleep_until(deadline) => timeout_error(),
        result = async {
            if handle.summary().driver_id.as_str() == "mysql" {
                super::mysql::require_strict_write_mode(handle).await?;
            }
            handle.begin_transaction(transaction_options(handle, read_only)).await
        } => return result,
    };
    let _ = tokio::time::timeout(TERMINAL_BUDGET, handle.abort_isolated()).await;
    Err(error)
}

// Dropping the response future does not stop a driver actor that received the command.
// Physically abort a disposable actor when its response misses the deadline.
pub(super) async fn finish(
    handle: &SessionHandle,
    command: impl Future<Output = Result<()>>,
    budget: Duration,
) -> bool {
    if let Ok(result) = tokio::time::timeout(budget, command).await {
        result.is_ok()
    } else {
        let _ = tokio::time::timeout(TERMINAL_BUDGET, handle.abort_isolated()).await;
        false
    }
}

pub(super) fn select_statement(
    handle: &SessionHandle,
    plan: &WritePlan,
    expected_schema: Option<postgresql_write::SchemaOid>,
) -> Result<PreparedStatement> {
    if handle.summary().driver_id.as_str() == "postgresql" {
        postgresql_write::validate_selection(&plan.database, plan.schema.as_deref())?;
        return Ok(PreparedStatement::PostgreSql(expected_schema));
    }
    let (sql, params) = prepare(handle, plan)?;
    Ok(PreparedStatement::Legacy(sql, params))
}

pub(super) fn prepare(
    handle: &SessionHandle,
    plan: &WritePlan,
) -> Result<(String, Vec<sqarvo_driver_api::Value>)> {
    if plan.schema.is_some() {
        return Err(Error::invalid_argument(
            ErrorCode::MCP_INVALID_ARGUMENT,
            "A schema selector is available only for PostgreSQL structured writes",
        ));
    }
    let unsupported = || {
        Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The driver does not support controlled writes",
        )
    };
    let dialect = handle.write_dialect().ok_or_else(unsupported)?;
    if handle.quote_identifier(&plan.table).is_none() {
        return Err(unsupported());
    }
    let (sql, params) = prepare_sql(plan, dialect, |name| {
        handle.quote_identifier(name).unwrap_or_default()
    })?;
    check_generated_sql(plan, dialect, &sql, &params)?;
    Ok((sql, params))
}

fn postgresql_policy_required() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "PostgreSQL structured writes require guarded native dispatch",
    )
}

fn timeout_error() -> Error {
    Error::new(
        ErrorCode::MCP_QUERY_TIMEOUT,
        ErrorCategory::Timeout,
        "The write exceeded its execution deadline",
    )
}

fn cancelled_error() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The client canceled the write",
    )
}
