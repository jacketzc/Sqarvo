//! Read-only view preview on the existing SQLite actor.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension};
use sqarvo_common::Result;
use sqarvo_driver_api::view_preview::{
    self, Checked, Flavor, MAX_BYTES, MAX_COLUMNS, MAX_ROWS, Output, Request, Source, State,
    TIME_BUDGET,
};
use sqarvo_driver_api::{Cell, Value};

use super::{MAIN_DATABASE, db_error};

pub(crate) fn run(connection: &mut Connection, request: &Request) -> Result<Output> {
    if request.is_cancelled() {
        return Ok(Output::empty(State::Cancelled));
    }
    if request.catalog != MAIN_DATABASE || !super::bounded_busy_timeout(connection)? {
        return Err(view_preview::unsupported());
    }
    let deadline = Instant::now() + TIME_BUDGET;
    let checked = view_preview::check(request, Flavor::Sqlite)?;
    connection
        .execute_batch("BEGIN DEFERRED")
        .map_err(db_error)?;
    let result = guard_and_read(connection, checked, request, deadline);
    connection.execute_batch("ROLLBACK").map_err(db_error)?;
    result
}

fn native_tables(connection: &Connection, sources: &[Source]) -> Result<Vec<String>> {
    let ambiguous_namespace: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name NOT IN ('main', 'temp'))
             OR EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE type IN ('table', 'view'))",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if ambiguous_namespace {
        return Err(view_preview::unsupported());
    }
    let mut tables = Vec::new();
    for source in sources {
        let table: Option<(String, String)> = connection.query_row(
            "SELECT name, type FROM pragma_table_list WHERE schema = 'main' AND name = ? COLLATE NOCASE",
            [&source.name], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(db_error)?;
        match table {
            Some((name, kind))
                if kind == "table" && !name.to_ascii_lowercase().starts_with("sqlite_") =>
            {
                if !tables.contains(&name) {
                    tables.push(name);
                }
            }
            // A recursive/derived query can name a relation with no native table.
            // The authorizer below rejects all physical reads not in `tables`.
            None => (),
            _ => return Err(view_preview::unsupported()),
        }
    }
    Ok(tables)
}

fn guard_and_read(
    connection: &mut Connection,
    checked: Checked<'_>,
    request: &Request,
    deadline: Instant,
) -> Result<Output> {
    let tables = Arc::new(native_tables(connection, &checked.sources)?);
    let old_length = connection
        .set_limit(Limit::SQLITE_LIMIT_LENGTH, 2 * 1024 * 1024)
        .map_err(db_error)?;
    let cancelled = request.cancelled.clone();
    let ctes = checked.ctes;
    let observed = Arc::new(
        (0..tables.len())
            .map(|_| AtomicBool::new(false))
            .collect::<Vec<_>>(),
    );
    let allowed_tables = tables.clone();
    let observed_reads = observed.clone();
    let result = (|| {
        connection
            .progress_handler(
                1000,
                Some(move || cancelled.load(Ordering::Acquire) || Instant::now() >= deadline),
            )
            .map_err(db_error)?;
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if ctx
                    .accessor
                    .is_some_and(|name| !ctes.iter().any(|cte| cte.eq_ignore_ascii_case(name)))
                {
                    return Authorization::Deny;
                }
                match ctx.action {
                    AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
                    // SQLite emits an extra table-level READ with empty column
                    // and no database for rowid and COUNT. The namespace above
                    // establishes main as the only possible native source.
                    AuthAction::Read {
                        table_name,
                        column_name,
                    } if (ctx.database_name == Some(MAIN_DATABASE)
                        || (ctx.database_name.is_none() && column_name.is_empty())) =>
                    {
                        if let Some(index) = allowed_tables
                            .iter()
                            .position(|table| table.eq_ignore_ascii_case(table_name))
                        {
                            observed_reads[index].store(true, Ordering::Relaxed);
                            Authorization::Allow
                        } else {
                            Authorization::Deny
                        }
                    }
                    AuthAction::Function { function_name }
                        if view_preview::builtin(function_name) =>
                    {
                        Authorization::Allow
                    }
                    _ => Authorization::Deny,
                }
            }))
            .map_err(db_error)?;
        read(connection, &checked.sql, request, deadline)
    })();
    connection
        .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .map_err(db_error)?;
    connection
        .progress_handler(0, None::<fn() -> bool>)
        .map_err(db_error)?;
    connection
        .set_limit(Limit::SQLITE_LIMIT_LENGTH, old_length)
        .map_err(db_error)?;
    result.map(|mut output| {
        if output.columns.is_some() {
            output.source_tables = tables
                .iter()
                .zip(observed.iter())
                .filter(|(_, read)| read.load(Ordering::Relaxed))
                .map(|(name, _)| name.clone())
                .collect();
        }
        output
    })
}

fn read(
    connection: &Connection,
    sql: &str,
    request: &Request,
    deadline: Instant,
) -> Result<Output> {
    if let Some(state) = interrupted(request, deadline) {
        return Ok(Output::empty(state));
    }
    let mut statement = match connection.prepare(sql) {
        Ok(statement) => statement,
        Err(error) => return database_result(error, request, deadline).map(Output::empty),
    };
    if !statement.readonly() || statement.parameter_count() != 0 {
        return Err(view_preview::unsupported());
    }
    if !(1..=MAX_COLUMNS).contains(&statement.column_count()) {
        return Err(view_preview::limit());
    }
    let columns = crate::session::column_metadata(&statement);
    let mut bytes = columns
        .iter()
        .map(|column| {
            column.name.len() + column.original_type_name.as_ref().map_or(0, String::len) + 48
        })
        .sum::<usize>();
    if bytes > MAX_BYTES {
        return Err(view_preview::limit());
    }
    let mut accepted = Vec::new();
    let mut rows = statement.query([]).map_err(db_error)?;
    let state = loop {
        if let Some(state) = interrupted(request, deadline) {
            break state;
        }
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break State::Complete,
            Err(error) => break database_result(error, request, deadline)?,
        };
        if accepted.len() == MAX_ROWS {
            break State::RowLimit;
        }
        let values = (0..columns.len())
            .map(|index| row.get_ref(index).map_err(db_error))
            .collect::<Result<Vec<_>>>()?;
        bytes = bytes.saturating_add(
            values
                .iter()
                .map(|value| match value {
                    ValueRef::Text(text) | ValueRef::Blob(text) => text.len() + 32,
                    _ => 32,
                })
                .sum::<usize>(),
        );
        if bytes > MAX_BYTES {
            break State::ByteLimit;
        }
        accepted.push(values.into_iter().map(cell).collect());
    };
    Ok(Output {
        columns: Some(columns),
        rows: accepted,
        state,
        source_tables: Vec::new(),
    })
}

fn interrupted(request: &Request, deadline: Instant) -> Option<State> {
    if request.is_cancelled() {
        Some(State::Cancelled)
    } else if Instant::now() >= deadline {
        Some(State::TimedOut)
    } else {
        None
    }
}

fn cell(value: ValueRef<'_>) -> Cell {
    match value {
        ValueRef::Text(bytes) => Cell::new(std::str::from_utf8(bytes).map_or_else(
            |_| Value::Bytes(bytes.to_vec()),
            |text| Value::Text(text.to_owned()),
        )),
        ValueRef::Blob(bytes) => Cell::new(Value::Bytes(bytes.to_vec())),
        _ => crate::session::map_value(value),
    }
}

fn database_result(error: rusqlite::Error, request: &Request, deadline: Instant) -> Result<State> {
    if let rusqlite::Error::SqliteFailure(detail, _) = &error {
        match detail.code {
            rusqlite::ErrorCode::OperationInterrupted => {
                if let Some(state) = interrupted(request, deadline) {
                    return Ok(state);
                }
            }
            rusqlite::ErrorCode::TooBig => return Ok(State::ByteLimit),
            rusqlite::ErrorCode::AuthorizationForStatementDenied => {
                return Err(view_preview::unsupported());
            }
            _ => (),
        }
    }
    Err(db_error(error))
}
