//! MySQL session safeguards for the supported 8.0 and 8.4 release series.

use sqarvo_common::{Error, ErrorCode, QueryId, Result};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::{ExecuteRequest, ExecutionStart, ParameterizedExecuteRequest, Value};

use crate::policy::write::WritePlan;

// Fix parsing and builtin-name resolution before any tool SQL on a read connection.
const READ_SESSION: &str = "SET SESSION transaction_read_only = ON, SESSION sql_mode =
    'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION,IGNORE_SPACE'";

pub(crate) async fn initialize_read_session(handle: &SessionHandle) -> Result<()> {
    let id = QueryId::new();
    require_version(handle, id).await?;
    let start = execute(handle, id, READ_SESSION).await?;
    if !matches!(start.statements.as_slice(), [statement] if !statement.has_result_set) {
        return Err(unverified());
    }
    let verified = scalar(
        handle,
        id,
        "SELECT CAST(@@SESSION.transaction_read_only = 1 AND @@SESSION.autocommit = 1
                     AND FIND_IN_SET('IGNORE_SPACE', @@SESSION.sql_mode) > 0 AS UNSIGNED)",
    )
    .await?;
    if matches!(verified, Value::UInt(1) | Value::Int(1)) {
        Ok(())
    } else {
        Err(unverified())
    }
}

pub(crate) async fn require_version(handle: &SessionHandle, id: QueryId) -> Result<()> {
    let version = scalar(handle, id, "SELECT VERSION()").await?;
    if matches!(version, Value::Text(version) if supported_version(&version)) {
        Ok(())
    } else {
        Err(unverified())
    }
}

pub(super) async fn require_strict_write_mode(handle: &SessionHandle) -> Result<()> {
    let verified = scalar(
        handle,
        QueryId::new(),
        "SELECT CAST((FIND_IN_SET('STRICT_ALL_TABLES', @@SESSION.sql_mode) > 0
                        OR FIND_IN_SET('STRICT_TRANS_TABLES', @@SESSION.sql_mode) > 0)
                     AND @@SESSION.sql_notes = 1 AS UNSIGNED)",
    )
    .await?;
    if matches!(verified, Value::UInt(1) | Value::Int(1)) {
        Ok(())
    } else {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Controlled MySQL writes require strict SQL mode and session notes",
        ))
    }
}

pub(super) async fn require_observable_write_diagnostics(
    handle: &SessionHandle,
    id: QueryId,
) -> Result<()> {
    // This constant read raises one conversion warning. Detect any intervening
    // driver SQL that would replace the diagnostic area before dispatching DML.
    let probe = scalar(
        handle,
        id,
        "SELECT CAST('sqarvo diagnostic probe' AS UNSIGNED)",
    )
    .await?;
    if matches!(probe, Value::Int(0) | Value::UInt(0)) && diagnostic_count(handle, id).await? == 1 {
        Ok(())
    } else {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The MySQL connection could not preserve statement diagnostics",
        ))
    }
}

pub(super) async fn require_clean_write_diagnostics(
    handle: &SessionHandle,
    id: QueryId,
) -> Result<()> {
    if diagnostic_count(handle, id).await? == 0 {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::MCP_INVALID_ARGUMENT,
            "MySQL reported diagnostics for the controlled write",
        ))
    }
}

async fn diagnostic_count(handle: &SessionHandle, id: QueryId) -> Result<u64> {
    // MySQL does not allow this diagnostic statement in the prepared protocol.
    // Read it immediately after DML on the same exclusive session. The count
    // includes notes and remains complete even when the server stores none.
    let result = handle
        .execute(ExecuteRequest {
            query_id: id,
            sql: "SHOW COUNT(*) WARNINGS".to_owned(),
            max_rows: Some(1),
            timeout: None,
        })
        .await?;
    match read_scalar(handle, id, result).await? {
        Value::UInt(count) => Ok(count),
        Value::Int(count) => u64::try_from(count).map_err(|_| unverified()),
        _ => Err(unverified()),
    }
}

pub(super) async fn verify_write_privileges(
    handle: &SessionHandle,
    plan: &WritePlan,
    query_id: QueryId,
) -> Result<()> {
    // Explain the checked statement so MySQL verifies the account's effective
    // grants on the target and referenced columns, including role grants.
    let (sql, params) = super::write_transaction::prepare(handle, plan)?;
    let result = handle
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id,
            sql: format!("EXPLAIN FORMAT=TRADITIONAL {sql}"),
            params,
            max_rows: Some(1),
            timeout: None,
        })
        .await?;
    if matches!(result.statements.as_slice(), [statement] if statement.has_result_set)
        && result
            .first_batch
            .is_some_and(|batch| !batch.rows.is_empty() && !batch.has_more)
    {
        Ok(())
    } else {
        let _ = handle.close_query(&query_id).await;
        Err(unverified())
    }
}

fn supported_version(version: &str) -> bool {
    let Some(patch) = version
        .strip_prefix("8.0.")
        .or_else(|| version.strip_prefix("8.4."))
    else {
        return false;
    };
    let patch = patch
        .strip_suffix("-commercial")
        .or_else(|| patch.strip_suffix("-log"))
        .unwrap_or(patch);
    !patch.is_empty() && patch.bytes().all(|byte| byte.is_ascii_digit())
}

async fn execute(handle: &SessionHandle, query_id: QueryId, sql: &str) -> Result<ExecutionStart> {
    handle
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id,
            sql: sql.to_owned(),
            params: Vec::new(),
            max_rows: Some(1),
            timeout: None,
        })
        .await
        .map_err(|error| {
            Error::new(
                error.code(),
                error.category(),
                "Could not verify the MySQL session safeguards",
            )
        })
}

async fn scalar(handle: &SessionHandle, id: QueryId, sql: &str) -> Result<Value> {
    let start = execute(handle, id, sql).await?;
    read_scalar(handle, id, start).await
}

async fn read_scalar(handle: &SessionHandle, id: QueryId, start: ExecutionStart) -> Result<Value> {
    if matches!(start.statements.as_slice(), [statement] if statement.has_result_set)
        && let Some(batch) = start.first_batch
        && !batch.has_more
        && let [row] = batch.rows.as_slice()
        && let [cell] = row.as_slice()
        && !cell.truncated
    {
        return Ok(cell.value.clone());
    }
    let _ = handle.close_query(&id).await;
    Err(unverified())
}

fn unverified() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "MCP could not verify the MySQL version or session safeguards",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_supported_mysql_series_only() {
        for version in ["8.0.46", "8.4.13", "8.4.13-commercial"] {
            assert!(supported_version(version), "{version}");
        }
        for version in [
            "5.7.44",
            "8.1.0",
            "8.4.",
            "9.0.0",
            "8.0.30-TiDB",
            "11.4.13-MariaDB",
        ] {
            assert!(!supported_version(version), "{version}");
        }
    }
}
