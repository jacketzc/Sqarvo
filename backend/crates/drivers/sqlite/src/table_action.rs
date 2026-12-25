//! SQLite whole-table DELETE. Validate the target while holding the write transaction.

use rusqlite::{Connection, Transaction, TransactionBehavior};

#[cfg(windows)]
pub(super) mod windows_file;

/// Identify a native file and verify that SQLite still owns that file at the
/// catalog path. Temporary or in-memory attachments are not a shared domain.
pub(super) fn file_domain(connection: &Connection, catalog: &str, path: &str) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let file = std::fs::metadata(path).ok()?;
        let mut moved = 0;
        connection
            .file_control(Some(catalog), rusqlite::FileControl::HasMoved(&mut moved))
            .ok()?;
        (moved == 0).then(|| format!("sqlite:{}:{}", file.dev(), file.ino()))
    }
    #[cfg(windows)]
    {
        windows_file::verified_domain(connection, catalog, path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (connection, catalog, path);
        None
    }
}
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{
    ObjectKind, ObjectRef,
    table_action::{ProtectedEditor, TableAction, impact_changed},
};

use crate::error::{OBJECT_NOT_FOUND, map_sqlite_error};
use crate::table_data::{EditTransaction, quote_identifier};

pub(super) const OUTCOME_UNKNOWN: ErrorCode =
    ErrorCode::from_static("table_data.action_outcome_unknown");

pub(super) fn execute(
    connection: &Connection,
    transaction: EditTransaction,
    object: &ObjectRef,
    action: TableAction,
    editors: &[ProtectedEditor],
    #[cfg(windows)] reservation: &mut Option<windows_file::Reservation>,
) -> Result<()> {
    if matches!(action, TableAction::Truncate) {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "SQLite has no native TRUNCATE TABLE",
        ));
    }
    if transaction != EditTransaction::None || !connection.is_autocommit() {
        return Err(Error::failed_precondition(
            ErrorCode::TRANSACTION_ALREADY_ACTIVE,
            "Finish the current transaction before emptying the table",
        ));
    }
    let name = &object.qualified_name;
    if object.kind != ObjectKind::Table
        || name.catalog.as_deref() != Some("main")
        || name.schema.is_some()
    {
        return Err(Error::not_found(
            OBJECT_NOT_FOUND,
            "The SQLite table target is invalid",
        ));
    }
    let map = |error| map_sqlite_error(error, "Could not empty the SQLite table");
    if connection.is_readonly("main").map_err(map)?
        || connection
            .pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))
            .map_err(map)?
    {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The SQLite connection is read-only",
        ));
    }
    if !connection
        .pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
        .map_err(map)?
    {
        return Err(Error::failed_precondition(
            ErrorCode::from_static("table_data.action_foreign_keys_disabled"),
            "Enable foreign key checks before emptying the table",
        ));
    }
    // The actor owns the reservation beyond this call if settlement fails.
    #[cfg(windows)]
    {
        *reservation = windows_file::reserve_write(connection)?;
    }
    // Do not depend on Transaction::drop, which discards rollback failures.
    // SQLite can also roll back automatically (e.g. SQLITE_INTERRUPT).
    let result = connection
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(map)
        .and_then(|()| delete_rows(connection, object, editors))
        .and_then(|()| {
            connection
                .execute_batch("COMMIT")
                .map_err(|error| unconfirmed_settlement("commit", error))
        });
    if !connection.is_autocommit() {
        connection
            .execute_batch("ROLLBACK")
            .map_err(|error| unconfirmed_settlement("rollback", error))?;
        if !connection.is_autocommit() || result.is_ok() {
            return Err(Error::new(
                OUTCOME_UNKNOWN,
                sqarvo_common::ErrorCategory::Unavailable,
                "SQLite could not confirm the table action settlement",
            ));
        }
    }
    result
}

fn delete_rows(write: &Connection, object: &ObjectRef, editors: &[ProtectedEditor]) -> Result<()> {
    let name = &object.qualified_name;
    let map = |error| map_sqlite_error(error, "Could not empty the SQLite table");
    let temp_triggers: bool = write
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE type = 'trigger')",
            [],
            |row| row.get(0),
        )
        .map_err(map)?;
    if temp_triggers {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Empty Table requires a session without temporary triggers",
        ));
    }
    match write.path() {
        Some("") => {} // Temporary and in-memory databases have no backing file.
        Some(_) => verify_main_file(write)?,
        None => {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "Empty Table requires a known SQLite database path",
            ));
        }
    }
    // table_list distinguishes ordinary tables from virtual and shadow tables.
    if !ordinary_table(write, &name.name).map_err(map)? {
        return Err(Error::not_found(
            OBJECT_NOT_FOUND,
            "The exact ordinary SQLite table was not found",
        ));
    }
    if !editors.is_empty() && !independent(write, object, editors).unwrap_or(false) {
        return Err(impact_changed());
    }
    let target = format!("main.{}", quote_identifier(&name.name));
    let rows_remain = bounded_delete(write, &target)?;
    if rows_remain {
        return Err(Error::failed_precondition(
            ErrorCode::from_static("table_data.rows_remain"),
            "Some rows remained after DELETE; the table action was rolled back",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_main_file(connection: &Connection) -> Result<()> {
    let mut moved = 0;
    connection
        .file_control(Some("main"), rusqlite::FileControl::HasMoved(&mut moved))
        .map_err(|error| map_sqlite_error(error, "Could not empty the SQLite table"))?;
    if moved != 0 {
        return Err(Error::failed_precondition(
            ErrorCode::from_static("table_data.action_file_moved"),
            "The SQLite file has moved; reconnect before running a table action",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_main_file(connection: &Connection) -> Result<()> {
    #[cfg(windows)]
    if windows_file::main_write_transaction(connection)
        && windows_file::verified_write_target(connection)
    {
        return Ok(());
    }
    #[cfg(not(windows))]
    let _ = connection;
    Err(Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "Empty Table requires verification of the opened SQLite file's identity",
    ))
}

fn unconfirmed_settlement(operation: &str, error: rusqlite::Error) -> Error {
    Error::new(
        OUTCOME_UNKNOWN,
        sqarvo_common::ErrorCategory::Unavailable,
        format!("SQLite could not confirm the table action {operation}"),
    )
    .with_source(map_sqlite_error(error, "Could not empty the SQLite table"))
}

/// Preview the same checks on a consistent SQLite read snapshot.
pub(super) fn preview_independence(
    connection: &Connection,
    transaction: EditTransaction,
    object: &ObjectRef,
    action: TableAction,
    editor: &ProtectedEditor,
) -> Result<bool> {
    if transaction != EditTransaction::None
        || !connection.is_autocommit()
        || !matches!(action, TableAction::Empty)
    {
        return Ok(false);
    }
    let snapshot = Transaction::new_unchecked(connection, TransactionBehavior::Deferred)
        .map_err(|error| map_sqlite_error(error, "Could not read table action dependencies"))?;
    Ok(independent(&snapshot, object, std::slice::from_ref(editor)).unwrap_or(false))
}

fn independent(
    connection: &Connection,
    object: &ObjectRef,
    editors: &[ProtectedEditor],
) -> rusqlite::Result<bool> {
    let name = &object.qualified_name;
    if object.kind != ObjectKind::Table
        || name.catalog.as_deref() != Some("main")
        || name.schema.is_some()
        || !ordinary_table(connection, &name.name)?
    {
        return Ok(false);
    }
    let generation =
        crate::query_edit::generation(connection).and_then(|version| version.parse().ok());
    for editor in editors {
        if generation.is_none()
            || generation != editor.query_identity
            || editor.name.catalog.as_deref() != Some("main")
            || editor.name.schema.is_some()
            || name.name.eq_ignore_ascii_case(&editor.name.name)
            || !ordinary_table(connection, &editor.name.name)?
        {
            return Ok(false);
        }
    }
    // A trigger on the target may reach any table. Foreign keys in either
    // direction may add reads, constraints, cascades, or trigger dispatch.
    connection.query_row(
        "SELECT NOT EXISTS (
             SELECT 1 FROM main.sqlite_schema WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE
             UNION ALL SELECT 1 FROM temp.sqlite_schema WHERE type = 'trigger'
             UNION ALL
               SELECT 1 FROM pragma_table_list AS t
               CROSS JOIN pragma_foreign_key_list(t.name, 'main') AS fk
               WHERE t.schema = 'main' AND t.type = 'table'
                 AND (t.name = ?1 COLLATE NOCASE OR fk.[table] = ?1 COLLATE NOCASE)
         )",
        [&name.name],
        |row| row.get(0),
    )
}

fn ordinary_table(connection: &Connection, name: &str) -> rusqlite::Result<bool> {
    if name.to_ascii_lowercase().starts_with("sqlite_") {
        return Ok(false);
    }
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                        WHERE schema = 'main' AND name = ?1 AND type = 'table')",
        [name],
        |row| row.get(0),
    )
}

// Join before commit or rollback so an interrupt cannot affect later work.
fn bounded_delete(write: &Connection, target: &str) -> Result<bool> {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    let (done, watch) = channel::<()>();
    let interrupt = write.get_interrupt_handle();
    let watchdog = std::thread::Builder::new()
        .name("sqarvo-sqlite-table-action".to_owned())
        .spawn(move || {
            let expired =
                watch.recv_timeout(Duration::from_secs(30)) == Err(RecvTimeoutError::Timeout);
            if expired {
                // The deadline can fall between DELETE and the verification
                // SELECT. Keep interrupting until both statements have stopped.
                loop {
                    interrupt.interrupt();
                    if watch.recv_timeout(Duration::from_millis(10))
                        != Err(RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            }
            expired
        })
        .map_err(|_| Error::internal("Could not start SQLite table action deadline"))?;
    let result = write
        .execute(&format!("DELETE FROM {target}"), [])
        .and_then(|_| {
            write.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {target})"),
                [],
                |row| row.get(0),
            )
        });
    drop(done);
    if watchdog.join().unwrap_or(true) {
        return Err(Error::new(
            ErrorCode::from_static("table_data.action_timeout"),
            sqarvo_common::ErrorCategory::Timeout,
            "SQLite table action exceeded its execution deadline",
        ));
    }
    result.map_err(|error| map_sqlite_error(error, "Could not empty the SQLite table"))
}
