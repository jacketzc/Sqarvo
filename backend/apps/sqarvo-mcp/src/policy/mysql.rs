//! MySQL 8.0 and 8.4 query policy for guarded MCP read sessions.

use std::ops::ControlFlow;

use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqlparser::ast::{Expr, TableFactor, Visit, Visitor};

use super::{CheckedSql, ast, fingerprint};

// Allow only builtins whose names resolve in the guarded session and whose
// effects fit a read query. Qualified and quoted calls can target routines.
const BUILTINS: &[&str] = &[
    "abs",
    "avg",
    "ceil",
    "ceiling",
    "char_length",
    "coalesce",
    "concat",
    "count",
    "curdate",
    "current_date",
    "current_timestamp",
    "database",
    "date",
    "date_add",
    "date_format",
    "date_sub",
    "dense_rank",
    "floor",
    "if",
    "ifnull",
    "json_array",
    "json_extract",
    "json_length",
    "json_object",
    "json_type",
    "json_unquote",
    "lag",
    "lead",
    "length",
    "lower",
    "max",
    "min",
    "now",
    "nullif",
    "rank",
    "round",
    "row_number",
    "substring",
    "sum",
    "trim",
    "upper",
    "version",
];

pub(crate) fn check_mysql_readonly(sql: &str) -> Result<CheckedSql> {
    // Native lexer directives, SQL-mode-dependent quoting and session variables
    // are excluded before parsing. This also rejects their spellings in literals.
    if sql.contains(['\\', '"', '\0', '\x1a', '@', '#']) || sql.contains("/*") || sql.contains("--")
    {
        return Err(denied());
    }
    let statement = ast::parse_readonly_statement(sql).map_err(|error| {
        if error.code() == ErrorCode::MCP_SQL_PARSE {
            Error::invalid_argument(
                ErrorCode::MCP_SQL_PARSE,
                "Could not verify the MySQL read-only query",
            )
        } else {
            denied()
        }
    })?;
    if statement.visit(&mut MysqlScanner).is_break() {
        return Err(denied());
    }
    Ok(CheckedSql {
        sql: sql.to_owned(),
        fingerprint: fingerprint::fingerprint_of(&statement),
    })
}

fn denied() -> Error {
    Error::new(
        ErrorCode::MCP_READONLY_VIOLATION,
        ErrorCategory::PermissionDenied,
        "The MySQL query contains syntax or a function outside the verified read-only policy",
    )
}

struct MysqlScanner;

impl Visitor for MysqlScanner {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if let Expr::Function(function) = expr {
            let [part] = function.name.0.as_slice() else {
                return ControlFlow::Break(());
            };
            if !part.as_ident().is_some_and(|name| {
                name.quote_style.is_none()
                    && BUILTINS.contains(&name.value.to_ascii_lowercase().as_str())
            }) {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, table: &TableFactor) -> ControlFlow<()> {
        match table {
            TableFactor::Table { args: None, .. }
            | TableFactor::Derived { .. }
            | TableFactor::NestedJoin { .. }
            | TableFactor::JsonTable { .. } => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_bounded_read_shapes_and_verified_builtins() {
        for sql in [
            "SELECT VERSION(), DATABASE()",
            "WITH c AS (SELECT 1 AS id) SELECT COUNT (*) FROM c",
            "SELECT JSON_EXTRACT(JSON_OBJECT('id', 1), '$.id')",
            "SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM sample",
        ] {
            assert!(check_mysql_readonly(sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn rejects_unverified_mysql_query_shapes() {
        for sql in [
            "SELECT 1 /*!80000 + 2 */",
            "SELECT /*+ MAX_EXECUTION_TIME(0) */ 1",
            "SELECT 1; SELECT 2",
            "SELECT @fixture := 1",
            "SELECT fixture.synthetic_function()",
            "SELECT `count`(1)",
            "WITH c AS (SELECT synthetic_function()) SELECT * FROM c",
            "SELECT * FROM synthetic_table_function()",
            "SELECT id FROM fixture_rows FOR UPDATE",
            "SELECT id FROM fixture_rows LOCK IN SHARE MODE",
            "EXPLAIN ANALYZE SELECT 1",
        ] {
            assert!(check_mysql_readonly(sql).is_err(), "{sql}");
        }
    }
}
