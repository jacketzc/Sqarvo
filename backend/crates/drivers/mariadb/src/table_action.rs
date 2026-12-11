//! Native MariaDB table actions on the actor's exact connection.

use mysql_async::{Conn, prelude::Queryable};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::{
    ObjectKind, ObjectRef, QualifiedName,
    table_action::{ProtectedEditor, TableAction, impact_changed},
};

use crate::error::{OBJECT_NOT_FOUND, map_error, server_code};
use crate::table_data::{
    EditTransaction, check_rollback_ack, lock_write_target, quote_identifier, unconfirmed_rollback,
};

pub(super) const OUTCOME_UNKNOWN: ErrorCode =
    ErrorCode::from_static("table_data.action_outcome_unknown");

/// Raw SQL, including dynamic statements, can acquire locks without a
/// transaction bit. Only these exact harmless session settings preserve proof.
pub(super) fn preserves_lock_knowledge(sql: &str) -> bool {
    matches!(
        sql.trim().to_ascii_uppercase().as_str(),
        "SET SESSION COMPLETION_TYPE='CHAIN'"
            | "SET SESSION COMPLETION_TYPE='RELEASE'"
            | "SET SESSION FOREIGN_KEY_CHECKS=0"
            | "SET SESSION FOREIGN_KEY_CHECKS=1"
            | "SET SESSION INNODB_TABLE_LOCKS=0"
            | "SET SESSION INNODB_TABLE_LOCKS=1"
    )
}

pub(super) fn unverified_lock_state() -> Error {
    Error::failed_precondition(
        ErrorCode::from_static("table_data.action_lock_state_unverified"),
        "Use a fresh browsing session for this table action; SQL may have acquired session locks",
    )
}

pub(super) async fn execute(
    conn: &mut Conn,
    transaction: EditTransaction,
    object: &ObjectRef,
    action: TableAction,
    editors: &[ProtectedEditor],
) -> Result<()> {
    if transaction != EditTransaction::None {
        return Err(Error::failed_precondition(
            ErrorCode::TRANSACTION_ALREADY_ACTIVE,
            "Finish the current transaction before running a whole-table action",
        ));
    }
    crate::query_edit::verify_autocommit(conn).await?;
    let Some((read_only, foreign_keys, cluster_provider)) = conn
        .query_first::<(bool, bool, String), _>(
            "SELECT @@SESSION.tx_read_only, @@SESSION.foreign_key_checks, @@GLOBAL.wsrep_provider",
        )
        .await
        .map_err(action_error)?
    else {
        return Err(Error::internal("MariaDB did not return session settings"));
    };
    if read_only {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The MariaDB session is read-only",
        ));
    }
    if !foreign_keys {
        return Err(Error::failed_precondition(
            ErrorCode::from_static("table_data.action_foreign_keys_disabled"),
            "Enable foreign key checks before running this table action",
        ));
    }
    if cluster_provider != "none" {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Whole-table operations require a standalone MariaDB server",
        ));
    }
    let name = &object.qualified_name;
    let Some(catalog) = name.catalog.as_deref().filter(|_| {
        object.kind == ObjectKind::Table && name.schema.is_none() && !name.name.is_empty()
    }) else {
        return Err(missing_table());
    };
    let target = format!(
        "{}.{}",
        quote_identifier(catalog),
        quote_identifier(&name.name)
    );
    match action {
        TableAction::Empty if editors.is_empty() => empty(conn, object).await,
        TableAction::Empty => Err(impact_changed()),
        TableAction::Truncate => truncate(conn, object, catalog, &target, editors).await,
    }
}

async fn empty(conn: &mut Conn, object: &ObjectRef) -> Result<()> {
    conn.query_drop("START TRANSACTION")
        .await
        .map_err(dispatch_error)?;
    let result = async {
        let target = lock_write_target(conn, object, None).await?;
        conn.query_drop(format!(
            "SET STATEMENT lock_wait_timeout=10, max_statement_time=30 FOR DELETE FROM {}",
            target.qualified
        ))
        .await
        .map_err(dispatch_error)
    }
    .await;
    if result
        .as_ref()
        .is_err_and(|error| error.code() == OUTCOME_UNKNOWN)
    {
        return result;
    }
    if let Err(error) = result {
        conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE")
            .await
            .map_err(|_| unknown())?;
        // The warning belongs to ROLLBACK. A subsequent verification query
        // would replace it, so capture it before reading the native state.
        let rollback = check_rollback_ack(conn);
        verify_settled(conn).await?;
        rollback?;
        // A deadlock may roll back before our ROLLBACK sees the transaction.
        // The later OK cannot prove that non-InnoDB trigger effects reverted.
        return Err(if error.code() == crate::error::DEADLOCK {
            unconfirmed_rollback().with_source(error)
        } else {
            error
        });
    }
    conn.query_drop("COMMIT AND NO CHAIN NO RELEASE")
        .await
        .map_err(|_| unknown())?;
    verify_settled(conn).await
}

async fn truncate(
    conn: &mut Conn,
    object: &ObjectRef,
    catalog: &str,
    target: &str,
    editors: &[ProtectedEditor],
) -> Result<()> {
    // Explicit native table locks survive the DDL's implicit commit. Require
    // the server's LOCK TABLES permission and fail before dispatch if it is absent.
    let lock_mode = conn
        .query_first::<bool, _>("SELECT @@SESSION.innodb_table_locks")
        .await
        .map_err(action_error)?;
    if lock_mode != Some(true) {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Native TRUNCATE requires InnoDB table locks to be enabled",
        ));
    }
    conn.query_drop(format!("LOCK TABLES {target} WRITE WAIT 5"))
        .await
        .map_err(dispatch_error)?;
    let outcome = async {
        verify_table(conn, catalog, &object.qualified_name.name, target).await?;
        if !editors.is_empty() {
            let id = crate::query_edit::table_id(conn, catalog, &object.qualified_name.name)
                .await
                .ok_or_else(impact_changed)?;
            if !editors.iter().all(|editor| {
                independent(object, TableAction::Truncate, editor)
                    && editor.query_identity.is_some_and(|original| original != id)
            }) {
                return Err(impact_changed());
            }
        }
        conn.query_drop(format!("TRUNCATE TABLE {target} WAIT 5"))
            .await
            .map_err(dispatch_error)
    }
    .await;
    if outcome
        .as_ref()
        .is_err_and(|error| error.code() == OUTCOME_UNKNOWN)
    {
        return outcome;
    }
    conn.query_drop("UNLOCK TABLES")
        .await
        .map_err(|_| unknown())?;
    verify_settled(conn).await?;
    outcome
}

/// Native TRUNCATE affects the locked base table. Foreign-key restrictions
/// may reject it, and it does not run DELETE triggers or cascade to other tables.
pub(super) fn independent(
    object: &ObjectRef,
    action: TableAction,
    editor: &ProtectedEditor,
) -> bool {
    fn simple_name(name: &QualifiedName) -> Option<(&str, &str)> {
        let catalog = name.catalog.as_deref()?;
        let simple = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        };
        (name.schema.is_none() && simple(catalog) && simple(&name.name))
            .then_some((catalog, &name.name))
    }
    if object.kind != ObjectKind::Table
        || !matches!(action, TableAction::Truncate)
        || editor.query_identity.is_none()
    {
        return false;
    }
    let Some((catalog, table)) = simple_name(&object.qualified_name) else {
        return false;
    };
    let Some((other_catalog, other_table)) = simple_name(&editor.name) else {
        return false;
    };
    !catalog.eq_ignore_ascii_case(other_catalog) || !table.eq_ignore_ascii_case(other_table)
}

async fn verify_settled(conn: &mut Conn) -> Result<()> {
    crate::query_edit::verify_autocommit(conn)
        .await
        .map_err(|_| unknown())
}

pub(super) fn unknown() -> Error {
    Error::new(
        OUTCOME_UNKNOWN,
        ErrorCategory::Unavailable,
        "MariaDB did not confirm the table action outcome; the session must be reconnected",
    )
}

fn dispatch_error(error: mysql_async::Error) -> Error {
    if server_code(&error).is_some() {
        action_error(error)
    } else {
        unknown().with_source(error)
    }
}

async fn verify_table(conn: &mut Conn, catalog: &str, name: &str, target: &str) -> Result<()> {
    let kind: Option<String> = conn
        .exec_first(
            "SELECT TABLE_TYPE FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
               AND BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?",
            (catalog, name, catalog, name),
        )
        .await
        .map_err(action_error)?;
    if kind.as_deref() != Some("BASE TABLE") {
        return Err(missing_table());
    }
    // Metadata can describe a permanent table even when a session-local
    // temporary table of the same name shadows the qualified identifier.
    let definition: Option<(String, String)> = conn
        .query_first(format!(
            "SET STATEMENT lock_wait_timeout=10 FOR SHOW CREATE TABLE {target}"
        ))
        .await
        .map_err(action_error)?;
    if !definition.is_some_and(|(_, sql)| sql.starts_with("CREATE TABLE ")) {
        return Err(missing_table());
    }
    Ok(())
}

fn missing_table() -> Error {
    Error::not_found(
        OBJECT_NOT_FOUND,
        "The exact permanent MariaDB base table was not found",
    )
}

fn action_error(error: mysql_async::Error) -> Error {
    map_error(error, "Could not confirm the MariaDB table action")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_truncate_of_provably_distinct_names_is_independent() {
        let object = ObjectRef {
            session_id: sqarvo_common::SessionId::new(),
            qualified_name: QualifiedName::new(Some("catalog".into()), None, "target"),
            kind: ObjectKind::Table,
        };
        let editor = |catalog: &str, table: &str| ProtectedEditor {
            name: QualifiedName::new(Some(catalog.to_owned()), None, table),
            query_identity: Some(42),
        };

        assert!(independent(
            &object,
            TableAction::Truncate,
            &editor("catalog", "other")
        ));
        assert!(independent(
            &object,
            TableAction::Truncate,
            &editor("other", "target")
        ));
        assert!(!independent(
            &object,
            TableAction::Truncate,
            &editor("CATALOG", "TARGET")
        ));
        assert!(!independent(
            &object,
            TableAction::Truncate,
            &editor("catalog", "tárget")
        ));
        assert!(!independent(
            &object,
            TableAction::Empty,
            &editor("catalog", "other")
        ));
    }
}
