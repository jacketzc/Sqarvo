//! Native MariaDB guards for the read-only table snapshot.

use std::collections::HashSet;

use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use sqarvo_common::{Error, ErrorCode, Result, TransactionId};
use sqarvo_driver_api::{BrowseOptions, ColumnMeta, IsolationLevel, ObjectRef, TransactionOptions};
use sqlparser::ast::{BinaryOperator, Expr, UnaryOperator};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use super::{
    SharedState, TransactionState, isolation_sql_from_server, open_transaction,
    transaction_already_active,
};
use crate::error::map_error;
use crate::metadata::{
    columns, find_table_entry, object_parts, primary_key, quote_identifier, show_create,
    table_data_database,
};
use crate::table_data::resolve_column;

pub(super) async fn session_isolation(conn: &mut Conn) -> mysql_async::Result<Option<String>> {
    // MariaDB 10.x exposes tx_isolation. Newer servers retain transaction_isolation.
    let statement = if conn.server_version() >= (11, 1, 1) {
        "SELECT @@SESSION.transaction_isolation"
    } else {
        "SELECT @@SESSION.tx_isolation"
    };
    conn.query_first(statement).await
}

pub(super) struct Settings {
    isolation: &'static str,
    statement_seconds: String,
    lock_seconds: u64,
}

pub(super) async fn begin(
    conn: &mut Conn,
    id: TransactionId,
    state: &SharedState,
    object: &ObjectRef,
    browse: &BrowseOptions,
    saved: &mut Option<Settings>,
) -> Result<()> {
    // START TRANSACTION would implicitly commit a caller's native transaction.
    if state.transaction() != TransactionState::None {
        return Err(transaction_already_active());
    }
    let settings: Option<(u8, String, u64)> = conn.query_first(
        "SELECT @@SESSION.in_transaction, CAST(@@SESSION.max_statement_time AS CHAR), @@SESSION.lock_wait_timeout",
    ).await.map_err(|error| map_error(error, "Failed to read MariaDB snapshot settings"))?;
    let Some((0, statement_seconds, lock_seconds)) = settings else {
        return Err(transaction_already_active());
    };
    let isolation = session_isolation(conn)
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB snapshot isolation"))?
        .as_deref()
        .and_then(isolation_sql_from_server)
        .ok_or_else(snapshot_unsupported)?;
    *saved = Some(Settings {
        isolation,
        statement_seconds,
        lock_seconds,
    });

    // Server-side limits also cover native work after a broken client socket.
    conn.query_drop(
        "SET SESSION max_statement_time = IF(@@SESSION.max_statement_time = 0, 5, LEAST(5, @@SESSION.max_statement_time)),          lock_wait_timeout = LEAST(3, @@SESSION.lock_wait_timeout)",
    ).await.map_err(|error| map_error(error, "Failed to bound MariaDB snapshot statements"))?;
    open_transaction(
        conn,
        id,
        TransactionOptions {
            isolation: IsolationLevel::RepeatableRead,
            read_only: true,
        },
        state,
        None,
    )
    .await?;
    pin(conn, object, browse).await
}

pub(super) async fn finish(
    conn: &mut Conn,
    id: TransactionId,
    state: &SharedState,
    settings: Settings,
) -> Result<()> {
    // Explicit modifiers override both CHAIN and RELEASE completion settings.
    let map = |error| map_error(error, "Failed to release the MariaDB snapshot");
    conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE")
        .await
        .map_err(map)?;
    conn.query_drop(format!(
        "SET SESSION TRANSACTION ISOLATION LEVEL {}",
        settings.isolation
    ))
    .await
    .map_err(map)?;
    conn.exec_drop(
        "SET SESSION max_statement_time = ? + 0e0, lock_wait_timeout = ?",
        (settings.statement_seconds, settings.lock_seconds),
    )
    .await
    .map_err(map)?;
    let active: Option<u8> = conn
        .query_first("SELECT @@SESSION.in_transaction")
        .await
        .map_err(map)?;
    if active != Some(0) {
        return Err(Error::failed_precondition(
            ErrorCode::TRANSACTION_FAILED,
            "MariaDB did not confirm that the table snapshot ended",
        ));
    }
    state.finish_transaction(id, false);
    Ok(())
}

fn snapshot_unsupported() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "A whole-table export requires a base table stored in MariaDB InnoDB",
    )
}

async fn pin(conn: &mut Conn, object: &ObjectRef, browse: &BrowseOptions) -> Result<()> {
    let name = object_parts(object)?;
    let database = table_data_database(conn, object).await?;
    let table = find_table_entry(conn, &database, name)
        .await?
        .ok_or_else(snapshot_unsupported)?
        .name;
    if table != object.qualified_name.name
        || object.qualified_name.catalog.as_deref() != Some(database.as_str())
    {
        return Err(snapshot_unsupported());
    }
    let qualified = format!(
        "{}.{}",
        quote_identifier(&database),
        quote_identifier(&table)
    );
    // Acquire MDL before confirming the table and its generated expressions.
    conn.query_drop(format!("SELECT 1 FROM {qualified} LIMIT 0"))
        .await
        .map_err(|error| map_error(error, "Failed to pin the MariaDB table snapshot"))?;
    let engine: Option<String> = conn.exec_first(
        "SELECT ENGINE FROM information_schema.TABLES WHERE BINARY TABLE_SCHEMA = BINARY ?          AND BINARY TABLE_NAME = BINARY ? AND TABLE_TYPE = 'BASE TABLE' AND ENGINE = 'InnoDB'",
        (&database, &table),
    ).await.map_err(|error| map_error(error, "Failed to verify MariaDB snapshot storage"))?;
    // A connection-local temporary table can shadow the catalog's base table.
    if engine.is_none()
        || !show_create(conn, "TABLE", &database, &table)
            .await?
            .text
            .starts_with("CREATE TABLE ")
    {
        return Err(snapshot_unsupported());
    }
    let key = primary_key(conn, object).await?;
    let columns = columns(conn, object).await?;
    if key.is_empty()
        || key
            .column_names()
            .into_iter()
            .any(|name| resolve_column(&columns, name) != Some(name))
    {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_NO_PRIMARY_KEY,
            "A whole-table export requires a primary key that gives every row a distinct sort position",
        ));
    }
    validate_order_and_filter(conn, &database, &table, &columns, browse).await
}

async fn validate_order_and_filter(
    conn: &mut Conn,
    database: &str,
    table: &str,
    columns: &[ColumnMeta],
    browse: &BrowseOptions,
) -> Result<()> {
    let used = browse.sort.iter().map(|key| key.column.as_str()).chain(
        browse
            .filter
            .iter()
            .flat_map(|filter| filter.conditions.iter().map(|term| term.column.as_str())),
    );
    let used: Vec<_> = used
        .filter_map(|name| resolve_column(columns, name))
        .collect();
    if used.is_empty() {
        return Ok(());
    }
    let definitions: Vec<(String, String, String, Option<String>)> = conn.exec(
        "SELECT COLUMN_NAME, IS_GENERATED, EXTRA, GENERATION_EXPRESSION FROM information_schema.COLUMNS          WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ? ORDER BY ORDINAL_POSITION",
        (database, table),
    ).await.map_err(|error| map_error(error, "Failed to read MariaDB snapshot column definitions"))?;

    let mut stable = HashSet::new();
    for (name, generated, extra, _) in &definitions {
        // Ordinary columns and STORED/PERSISTENT expressions are materialized.
        if generated == "NEVER" || (generated == "ALWAYS" && extra.contains("STORED GENERATED")) {
            stable.insert(name.to_ascii_lowercase());
        }
    }
    for (name, generated, extra, expression) in &definitions {
        // MariaDB resolves virtual-to-virtual dependencies in definition order.
        if generated == "ALWAYS"
            && extra.contains("VIRTUAL GENERATED")
            && expression
                .as_deref()
                .is_some_and(|text| deterministic_expression(text, &stable))
        {
            stable.insert(name.to_ascii_lowercase());
        }
    }
    if used
        .iter()
        .any(|name| !stable.contains(&name.to_ascii_lowercase()))
    {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Whole-table export cannot verify a virtual generated sort or filter column. Clear that sort or filter, or use a stored column.",
        ));
    }
    Ok(())
}

fn deterministic_expression(sql: &str, stable: &HashSet<String>) -> bool {
    if sql.len() > 8 * 1024 {
        return false;
    }
    let Ok(mut parser) = Parser::new(&MySqlDialect {}).try_with_sql(sql) else {
        return false;
    };
    parser.parse_expr().is_ok_and(|expr| {
        parser.peek_token().token == Token::EOF && expression_is_stable(&expr, stable)
    })
}

// Only operators with no external inputs are accepted. Functions, variable
// references and unclassified expressions are deliberately unproven.
fn expression_is_stable(expr: &Expr, stable: &HashSet<String>) -> bool {
    match expr {
        Expr::Identifier(name) => stable.contains(&name.value.to_ascii_lowercase()),
        Expr::Value(_) => true,
        Expr::Nested(inner) | Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
            expression_is_stable(inner, stable)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus | UnaryOperator::Not,
            expr,
        } => expression_is_stable(expr, stable),
        Expr::BinaryOp { left, op, right } => {
            matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::Modulo
                    | BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
                    | BinaryOperator::And
                    | BinaryOperator::Or
            ) && expression_is_stable(left, stable)
                && expression_is_stable(right, stable)
        }
        _ => false,
    }
}
