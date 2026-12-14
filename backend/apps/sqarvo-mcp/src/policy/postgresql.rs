//! PostgreSQL query and plan admission for independently guarded MCP sessions.

use std::ops::ControlFlow;

use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqlparser::ast::{
    ArrayElemTypeDef, BinaryOperator, DataType, DateTimeField, Expr, ObjectName, Query, SetExpr,
    TableFactor, Value, ValueWithSpan, Visit, VisitMut, Visitor, VisitorMut,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::tokenizer::{Token, Tokenizer};

use super::{CheckedSql, SqlFingerprint, ast, sha256_hex};

const BUILTINS: &[&str] = &[
    "abs",
    "array_agg",
    "array_length",
    "avg",
    "ceil",
    "char_length",
    "count",
    "current_database",
    "date_part",
    "date_trunc",
    "dense_rank",
    "floor",
    "jsonb_agg",
    "jsonb_array_length",
    "lag",
    "lead",
    "length",
    "lower",
    "max",
    "min",
    "now",
    "rank",
    "round",
    "row_number",
    "sum",
    "upper",
];

/// Screen caller SQL before submitting it to a native PostgreSQL read session.
pub(crate) fn check_readonly(sql: &str) -> Result<CheckedSql> {
    // Remove one optional terminator. The driver also accepts scripts, so send
    // no semicolons at all, including ones inside quoted text. Exclude comments
    // and backslash escapes from this subset before the two lexers see it.
    let sql = sql.trim_end();
    let sql = sql.strip_suffix(';').unwrap_or(sql);
    if sql.contains([';', '\\', '\0']) || sql.contains("--") || sql.contains("/*") {
        return Err(denied());
    }

    let dialect = PostgreSqlDialect {};
    // An explicit OPERATOR can choose a different schema, including in window
    // and aggregate ORDER BY clauses. Disallow this syntax at the token level.
    if Tokenizer::new(&dialect, sql)
        .tokenize()
        .map_err(|_| parse_error())?
        .iter()
        .any(|token| matches!(token, Token::Word(word) if word.quote_style.is_none()
            && (word.value.eq_ignore_ascii_case("operator") || word.value.eq_ignore_ascii_case("uescape"))))
    {
        return Err(denied());
    }

    let mut statement =
        ast::parse_readonly_statement_with_dialect(sql, &dialect, false).map_err(|error| {
            if error.code() == ErrorCode::MCP_SQL_PARSE {
                parse_error()
            } else {
                denied()
            }
        })?;
    if statement.visit(&mut PostgresqlScanner).is_break() {
        return Err(denied());
    }

    let _ = VisitMut::visit(&mut statement, &mut MaskValues);
    let normalized = statement.to_string();
    let fingerprint = SqlFingerprint {
        sha256_hex: sha256_hex(normalized.as_bytes()),
        normalized,
    };
    Ok(CheckedSql {
        sql: sql.to_owned(),
        fingerprint,
    })
}

/// Build a plan-only statement after screening the original query.
pub(crate) fn check_explain(sql: &str) -> Result<CheckedSql> {
    let mut checked = check_readonly(sql)?;
    checked.sql = format!("EXPLAIN (ANALYZE FALSE, FORMAT TEXT) {}", checked.sql);
    Ok(checked)
}

fn denied() -> Error {
    Error::new(
        ErrorCode::MCP_READONLY_VIOLATION,
        ErrorCategory::PermissionDenied,
        "The PostgreSQL query uses syntax outside the verified read-only subset",
    )
}

fn parse_error() -> Error {
    Error::invalid_argument(
        ErrorCode::MCP_SQL_PARSE,
        "Could not parse the PostgreSQL read-only query",
    )
}

fn allowed_function(name: &ObjectName) -> bool {
    let function = match name.0.as_slice() {
        [function] => function,
        [schema, function]
            if schema.as_ident().is_some_and(|ident| {
                ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("pg_catalog")
            }) =>
        {
            function
        }
        _ => return false,
    };
    function.as_ident().is_some_and(|ident| {
        ident.quote_style.is_none()
            && BUILTINS
                .iter()
                .any(|builtin| ident.value.eq_ignore_ascii_case(builtin))
    })
}

fn allowed_cast(data_type: &DataType) -> bool {
    match data_type {
        DataType::Array(ArrayElemTypeDef::SquareBracket(element, None)) => allowed_cast(element),
        DataType::BigInt(_)
        | DataType::Boolean
        | DataType::Bytea
        | DataType::Date
        | DataType::DoublePrecision
        | DataType::Int(_)
        | DataType::Integer(_)
        | DataType::Interval { .. }
        | DataType::JSON
        | DataType::JSONB
        | DataType::Numeric(_)
        | DataType::Real
        | DataType::SmallInt(_)
        | DataType::Text
        | DataType::Time(_, _)
        | DataType::Timestamp(_, _)
        | DataType::Uuid
        | DataType::Varchar(_) => true,
        _ => false,
    }
}

struct PostgresqlScanner;

impl Visitor for PostgresqlScanner {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        // Parenthesized queries and CTEs get their own visit. Inspect both
        // operands of set operations, which can contain bare TABLE or VALUES.
        let mut bodies = vec![query.body.as_ref()];
        while let Some(body) = bodies.pop() {
            match body {
                SetExpr::Select(_) | SetExpr::Query(_) => {}
                SetExpr::SetOperation { left, right, .. } => {
                    bodies.push(right);
                    bodies.push(left);
                }
                _ => return ControlFlow::Break(()),
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Function(function) if !allowed_function(&function.name) => ControlFlow::Break(()),
            Expr::Cast { data_type, .. }
            | Expr::TypedString(sqlparser::ast::TypedString { data_type, .. })
                if !allowed_cast(data_type) =>
            {
                ControlFlow::Break(())
            }
            Expr::BinaryOp {
                op: BinaryOperator::Custom(_) | BinaryOperator::PGCustomBinaryOperator(_),
                ..
            }
            | Expr::AnyOp {
                compare_op: BinaryOperator::Custom(_) | BinaryOperator::PGCustomBinaryOperator(_),
                ..
            }
            | Expr::AllOp {
                compare_op: BinaryOperator::Custom(_) | BinaryOperator::PGCustomBinaryOperator(_),
                ..
            } => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_table_factor(&mut self, table: &TableFactor) -> ControlFlow<()> {
        match table {
            TableFactor::Table {
                args: None,
                sample: None,
                ..
            }
            | TableFactor::Derived { sample: None, .. }
            | TableFactor::NestedJoin { .. } => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    }

    fn pre_visit_value(&mut self, value: &ValueWithSpan) -> ControlFlow<()> {
        if matches!(value.value, Value::Placeholder(_)) {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

struct MaskValues;

impl VisitorMut for MaskValues {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        // sqlparser represents a quoted EXTRACT field as an identifier.
        if let Expr::Extract {
            field: DateTimeField::Custom(field),
            ..
        } = expr
            && field.quote_style.is_some()
        {
            "?".clone_into(&mut field.value);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_value(&mut self, value: &mut ValueWithSpan) -> ControlFlow<()> {
        // This includes typed and dollar-quoted literals in PostgreSQL.
        if !matches!(value.value, Value::Null | Value::Boolean(_)) {
            value.value = Value::Placeholder("?".to_owned());
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_postgresql_reads_with_qualified_relations_and_catalog_builtins() {
        for sql in [
            r#"SELECT DISTINCT ON (id) id, payload->>'field' FROM fixture."Sample" ORDER BY id"#,
            "WITH c AS (SELECT 1 AS id) SELECT pg_catalog.COUNT(*) FROM c",
            "SELECT 2 = ANY(ARRAY[1, 2]::integer[]), 'payload'::text",
            "SELECT row_number() OVER (ORDER BY id) FROM fixture.sample",
        ] {
            assert!(check_readonly(sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn rejects_unverified_shapes_for_reads_and_plans() {
        for sql in [
            "SELECT 1; SELECT 2",
            "SELECT 1 /* fixture */",
            "SELECT 'one;two'",
            r"SELECT E'synthetic\ntext'",
            "SELECT $1",
            "EXPLAIN (ANALYZE TRUE) SELECT 1",
            "SET TRANSACTION READ WRITE",
            "WITH c AS (DELETE FROM fixture.sample RETURNING id) SELECT * FROM c",
            "SELECT * INTO TEMP TABLE fixture_copy FROM fixture.sample",
            "SELECT id FROM fixture.sample FOR NO KEY UPDATE SKIP LOCKED",
            "SELECT id FROM fixture.sample FOR KEY SHARE",
            "SELECT nextval('fixture.seq')",
            "SELECT pg_catalog.pg_advisory_lock(42)",
            "SELECT pg_catalog.set_config('application_name', 'fixture', false)",
            "SELECT pg_catalog.pg_notify('fixture', 'message')",
            "SELECT pg_catalog.pg_read_file('synthetic-file')",
            "SELECT fixture.count(1)",
            r#"SELECT "count"(1)"#,
            "SELECT * FROM LATERAL fixture.synthetic_function()",
            "SELECT * FROM fixture.sample TABLESAMPLE fixture_method(1)",
            "WITH c AS (SELECT fixture.synthetic_function()) SELECT * FROM c",
            "SELECT 'fixture'::fixture.synthetic_type[]",
            "SELECT 1 OPERATOR(fixture.+) 1",
            "SELECT id FROM fixture.sample ORDER BY id USING OPERATOR(fixture.<)",
        ] {
            for check in [check_readonly, check_explain] {
                let error = check(sql).expect_err(sql);
                assert!(
                    matches!(
                        error.code(),
                        ErrorCode::MCP_SQL_PARSE | ErrorCode::MCP_READONLY_VIOLATION
                    ),
                    "{sql}: {error}"
                );
            }
        }
    }

    #[test]
    fn errors_and_fingerprint_omit_literal_content() {
        let sql = "SELECT $$fixture-secret$$, DATE '2026-01-02';  ";
        let checked = check_readonly(sql).unwrap();
        let plan = check_explain(sql).unwrap();
        assert_eq!(
            plan.sql,
            "EXPLAIN (ANALYZE FALSE, FORMAT TEXT) SELECT $$fixture-secret$$, DATE '2026-01-02'"
        );
        assert_eq!(plan.fingerprint, checked.fingerprint);
        assert!(!checked.fingerprint.normalized.contains("fixture-secret"));
        assert!(!checked.fingerprint.normalized.contains("2026-01-02"));

        let parse = check_readonly("SELECT 'fixture-secret").unwrap_err();
        assert_eq!(parse.code(), ErrorCode::MCP_SQL_PARSE);
        assert!(!parse.message().contains("fixture-secret"));
        let policy =
            check_readonly("SELECT id INTO fixture_secret FROM fixture.sample").unwrap_err();
        assert_eq!(policy.code(), ErrorCode::MCP_READONLY_VIOLATION);
        assert!(!policy.message().contains("fixture_secret"));
    }

    #[test]
    fn set_operations_require_select_in_each_query_body() {
        let select = "WITH c AS (SELECT 1 AS id UNION ALL (SELECT 2)) SELECT id FROM c";
        assert!(check_readonly(select).is_ok());
        assert!(check_explain(select).is_ok());
        assert_eq!(
            check_readonly("TABLE fixture.sample").unwrap_err().code(),
            ErrorCode::MCP_SQL_PARSE
        );

        for sql in [
            "VALUES (1)",
            "WITH c AS (VALUES (1)) SELECT * FROM c",
            "WITH c AS (SELECT 1) TABLE c",
            "SELECT * FROM (TABLE fixture.sample) AS s",
            "SELECT 1 UNION ALL VALUES (2)",
            "SELECT 1 UNION ALL (TABLE fixture.sample)",
        ] {
            for check in [check_readonly, check_explain] {
                assert_eq!(
                    check(sql).expect_err(sql).code(),
                    ErrorCode::MCP_READONLY_VIOLATION,
                    "{sql}"
                );
            }
        }
    }

    #[test]
    fn fingerprints_mask_quoted_extract_fields_in_reads_and_plans() {
        let sql = "SELECT EXTRACT('year' FROM DATE '2026-01-02')";
        let read = check_readonly(sql).unwrap();
        let plan = check_explain("SELECT EXTRACT('month' FROM DATE '2026-03-04')").unwrap();
        assert_eq!(read.sql, sql);
        assert_eq!(read.fingerprint, plan.fingerprint);
        assert!(read.fingerprint.normalized.contains("EXTRACT('?' FROM"));
        assert!(!read.fingerprint.normalized.contains("2026-01-02"));
        let keyword = check_readonly("SELECT EXTRACT(YEAR FROM DATE '2026-01-02')").unwrap();
        assert!(keyword.fingerprint.normalized.contains("EXTRACT(YEAR FROM"));
    }
}
