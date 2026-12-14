//! Native admission checks for a dedicated PostgreSQL MCP read session.

use std::time::Duration;

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::{ExecutionStart, ParameterizedExecuteRequest, Value};

const SESSION_SETTINGS: &[&str] = &[
    "SET SESSION search_path TO pg_catalog, pg_temp",
    "SET SESSION standard_conforming_strings TO on",
    "SET SESSION row_security TO on",
    "SET SESSION default_transaction_read_only TO on",
];

// Check both the effective transaction mode and the mode used by the next
// implicit transaction. The session has no temporary schema and resolves
// unqualified types and routines in pg_catalog.
// Resolve the probe's own operators and types explicitly because the session's
// search path is still untrusted while the probe is parsed.
const VERIFY_SESSION: &str = "
SELECT pg_catalog.current_setting('default_transaction_read_only') OPERATOR(pg_catalog.=) 'on'
   AND pg_catalog.current_setting('transaction_read_only') OPERATOR(pg_catalog.=) 'on'
   AND pg_catalog.current_setting('standard_conforming_strings') OPERATOR(pg_catalog.=) 'on'
   AND pg_catalog.current_setting('row_security') OPERATOR(pg_catalog.=) 'on'
   AND pg_catalog.current_setting('client_encoding') OPERATOR(pg_catalog.=) 'UTF8'
   AND pg_catalog.current_setting('server_encoding') OPERATOR(pg_catalog.=) 'UTF8'
   AND pg_catalog.current_setting('search_path') OPERATOR(pg_catalog.=) 'pg_catalog, pg_temp'
   AND pg_catalog.current_schemas(false) OPERATOR(pg_catalog.=) ARRAY['pg_catalog'::pg_catalog.name]
   AND pg_catalog.pg_my_temp_schema() OPERATOR(pg_catalog.=) 0::pg_catalog.oid
   AND pg_catalog.current_setting('server_version_num')::pg_catalog.int4 OPERATOR(pg_catalog.>=) 150000
   AND pg_catalog.current_setting('server_version_num')::pg_catalog.int4 OPERATOR(pg_catalog.<) 200000
   AND EXISTS (SELECT 1 FROM pg_catalog.pg_settings
       WHERE name OPERATOR(pg_catalog.=) 'statement_timeout' AND unit OPERATOR(pg_catalog.=) 'ms'
       AND setting::pg_catalog.int8 OPERATOR(pg_catalog.=) $1::pg_catalog.int8),
       CURRENT_USER OPERATOR(pg_catalog.=) SESSION_USER
   AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles AS login
       JOIN pg_catalog.pg_database AS d ON d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()
       WHERE login.rolname OPERATOR(pg_catalog.=) CURRENT_USER
       AND login.rolcanlogin AND login.oid OPERATOR(pg_catalog.<>) d.datdba
       AND NOT (login.rolsuper OR login.rolcreatedb OR login.rolcreaterole OR login.rolreplication OR login.rolbypassrls)
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class AS relation
           WHERE relation.relowner OPERATOR(pg_catalog.=) login.oid))
   AND NOT pg_catalog.has_database_privilege(pg_catalog.current_database(), 'CREATE,TEMPORARY')
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace AS n
       WHERE pg_catalog.has_schema_privilege(n.oid, 'CREATE'))
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles AS r
       WHERE r.rolname OPERATOR(pg_catalog.<>) CURRENT_USER AND pg_catalog.pg_has_role(r.oid, 'MEMBER'))";

/// Establish and verify the native guard before publishing a fresh session.
///
/// The caller must own the unpublished physical session exclusively and retire
/// it on error or cancellation. Lease it only for MCP reads and plans. The
/// login cannot own relations because table owners can bypass row security.
/// Grant access only to trusted objects. Views, types, policies, and extensions
/// can invoke server code independently of the submitted SQL shape.
pub(crate) async fn initialize_read_session(
    handle: &SessionHandle,
    timeout: Duration,
) -> Result<()> {
    tokio::time::timeout(timeout, async {
        require_idle_session(handle).await?;

        let millis = timeout_millis(timeout);
        // The numeric timeout comes from the effective MCP limits.
        let native_timeout = format!("SET SESSION statement_timeout TO {millis}");
        for sql in SESSION_SETTINGS
            .iter()
            .copied()
            .chain([native_timeout.as_str()])
        {
            let id = QueryId::new();
            let start = execute(handle, sql, Vec::new(), timeout, id).await?;
            if !matches!(start.statements.as_slice(), [statement] if statement.index == 0 && !statement.has_result_set)
                || start.first_batch.is_some()
            {
                let _ = handle.close_query(&id).await;
                return Err(unverified());
            }
        }

        probe_read_session(handle, timeout, QueryId::new()).await
    })
    .await
    .map_err(|_| {
        Error::new(
            ErrorCode::MCP_QUERY_TIMEOUT,
            ErrorCategory::Timeout,
            "PostgreSQL read session initialization timed out",
        )
    })?
}

/// Recheck the guard under the same exclusive physical session lease as the
/// subsequent query or plan. Use the initialization timeout as the expected
/// native statement limit. The caller bounds the entire operation and retires
/// the session if the probe fails or is cancelled.
pub(crate) async fn verify_read_session(
    handle: &SessionHandle,
    timeout: Duration,
    query_id: QueryId,
) -> Result<()> {
    require_idle_session(handle).await?;
    probe_read_session(handle, timeout, query_id).await
}

async fn require_idle_session(handle: &SessionHandle) -> Result<()> {
    if handle.summary().driver_id.as_str() != "postgresql"
        || handle
            .session_context()
            .await
            .map_err(|error| sanitize(&error))?
            .transaction_open
            != Some(false)
    {
        return Err(unverified());
    }
    Ok(())
}

fn timeout_millis(timeout: Duration) -> i64 {
    i64::from(
        i32::try_from(timeout.as_millis())
            .unwrap_or(i32::MAX)
            .max(1),
    )
}

async fn probe_read_session(
    handle: &SessionHandle,
    timeout: Duration,
    query_id: QueryId,
) -> Result<()> {
    let params = vec![Value::Int(timeout_millis(timeout))];
    let start = execute(handle, VERIFY_SESSION, params, timeout, query_id).await?;
    let result = verify_response(&start);
    if result.is_err() {
        let _ = handle.close_query(&query_id).await;
    }
    result
}

async fn execute(
    handle: &SessionHandle,
    sql: &str,
    params: Vec<Value>,
    timeout: Duration,
    query_id: QueryId,
) -> Result<ExecutionStart> {
    handle
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id,
            sql: sql.to_owned(),
            params,
            max_rows: Some(1),
            timeout: Some(timeout),
        })
        .await
        .map_err(|error| sanitize(&error))
}

fn verify_response(start: &ExecutionStart) -> Result<()> {
    if matches!(start.statements.as_slice(), [statement] if statement.index == 0 && statement.has_result_set)
        && let Some(batch) = &start.first_batch
        && batch.statement_index == 0
        && !batch.has_more
        && batch.next_cursor.is_none()
        && let [row] = batch.rows.as_slice()
        && let [mode, role] = row.as_slice()
        && !mode.truncated
        && !role.truncated
        && mode.value == Value::Bool(true)
    {
        return match role.value {
            Value::Bool(true) => Ok(()),
            Value::Bool(false) => Err(Error::new(
                ErrorCode::MCP_CONNECTION_DENIED,
                ErrorCategory::PermissionDenied,
                "PostgreSQL MCP requires a dedicated login without relation ownership or elevated, inherited, schema creation or temporary object privileges",
            )),
            _ => Err(unverified()),
        };
    }
    Err(unverified())
}

fn sanitize(error: &Error) -> Error {
    Error::new(
        error.code(),
        error.category(),
        "Could not establish the PostgreSQL read session safeguards",
    )
}

fn unverified() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "MCP could not verify the PostgreSQL version, parsing settings, or native read-only mode",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_driver_api::{Cell, ResultBatch, StatementSummary};

    fn response(mode: Cell, role: Cell) -> ExecutionStart {
        ExecutionStart::single(
            StatementSummary {
                index: 0,
                sql_preview: String::new(),
                columns: Vec::new(),
                rows_affected: None,
                has_result_set: true,
                elapsed: None,
            },
            Some(ResultBatch {
                statement_index: 0,
                rows: vec![vec![mode, role]],
                next_cursor: None,
                has_more: false,
            }),
        )
    }

    #[test]
    fn requires_both_native_guard_and_role_approval() {
        let enabled = Cell::new(Value::Bool(true));
        let disabled = Cell::new(Value::Bool(false));
        assert!(verify_response(&response(enabled.clone(), enabled.clone())).is_ok());
        assert_eq!(
            verify_response(&response(disabled.clone(), enabled.clone()))
                .unwrap_err()
                .code(),
            ErrorCode::CAPABILITY_UNSUPPORTED,
        );
        assert_eq!(
            verify_response(&response(enabled, disabled))
                .unwrap_err()
                .code(),
            ErrorCode::MCP_CONNECTION_DENIED,
        );
    }

    #[test]
    fn rejects_unknown_or_incomplete_driver_evidence() {
        let enabled = Cell::new(Value::Bool(true));
        let mut more = response(enabled.clone(), enabled.clone());
        more.first_batch.as_mut().unwrap().has_more = true;
        let mut wrong_statement = response(enabled.clone(), enabled.clone());
        wrong_statement
            .first_batch
            .as_mut()
            .unwrap()
            .statement_index = 1;
        for start in [
            ExecutionStart::script_complete(),
            more,
            wrong_statement,
            response(Cell::truncated(Value::Bool(true)), enabled.clone()),
            response(enabled.clone(), Cell::new(Value::Null)),
            response(Cell::new(Value::Text("on".to_owned())), enabled),
        ] {
            assert_eq!(
                verify_response(&start).unwrap_err().code(),
                ErrorCode::CAPABILITY_UNSUPPORTED
            );
        }
    }

    #[test]
    fn driver_errors_preserve_classification_without_native_details() {
        let error = sanitize(&Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "fixture-secret",
        ));
        assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        assert!(!error.message().contains("fixture-secret"));
    }
}
