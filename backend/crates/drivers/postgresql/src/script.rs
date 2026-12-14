//! PostgreSQL statement boundaries from the existing dialect tokenizer.

use sqarvo_common::{Error, ErrorCode, Result};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::error::unsupported;

const MAX_STATEMENTS: usize = 128;

pub(crate) fn segments(sql: &str) -> Result<Option<Vec<&str>>> {
    let Ok(tokens) = Tokenizer::new(&PostgreSqlDialect {}, sql)
        .with_unescape(false)
        .tokenize_with_location()
    else {
        // Let the server diagnose native SQL that the auxiliary tokenizer
        // cannot recognize. The extended protocol accepts one statement.
        return Ok(None);
    };
    let mut starts = vec![0];
    starts.extend(sql.match_indices('\n').map(|(offset, _)| offset + 1));
    let mut output = Vec::new();
    let mut start = 0;
    let mut contains_statement = false;
    let mut begin = false;
    for token in tokens {
        match token.token {
            Token::Whitespace(_) => {}
            Token::SemiColon => {
                if contains_statement {
                    let location = token.span.start;
                    let line =
                        usize::try_from(location.line.saturating_sub(1)).unwrap_or(usize::MAX);
                    let column =
                        usize::try_from(location.column.saturating_sub(1)).unwrap_or(usize::MAX);
                    let line_start = *starts.get(line).ok_or_else(invalid_boundary)?;
                    let (offset, ch) = sql[line_start..]
                        .char_indices()
                        .nth(column)
                        .ok_or_else(invalid_boundary)?;
                    let end = line_start + offset;
                    if ch != ';' || end < start {
                        return Err(invalid_boundary());
                    }
                    output.push(&sql[start..end]);
                    start = end + 1;
                    contains_statement = false;
                    if output.len() > MAX_STATEMENTS {
                        return Err(invalid_boundary());
                    }
                }
                begin = false;
            }
            Token::Word(word) if word.quote_style.is_none() => {
                if begin && word.value.eq_ignore_ascii_case("ATOMIC") {
                    // SQL-language routine bodies can contain unquoted,
                    // nested statements. Leave the full statement to PostgreSQL.
                    return Ok(None);
                }
                if !contains_statement && word.value.eq_ignore_ascii_case("COPY") {
                    return Err(unsupported(
                        "PostgreSQL COPY requires a separate copy protocol operation",
                    ));
                }
                begin = word.value.eq_ignore_ascii_case("BEGIN");
                contains_statement = true;
            }
            _ => {
                begin = false;
                contains_statement = true;
            }
        }
    }
    if contains_statement {
        output.push(&sql[start..]);
    }
    if output.len() > MAX_STATEMENTS {
        return Err(invalid_boundary());
    }
    Ok(Some(output))
}

fn invalid_boundary() -> Error {
    Error::invalid_argument(
        ErrorCode::QUERY_SCRIPT_TOO_LARGE,
        "PostgreSQL script exceeds its statement limit or has an invalid boundary",
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Receipt {
    Streaming,
    NativeCount,
    UnknownCount,
}

impl Receipt {
    pub(crate) fn can_stream(self) -> bool {
        matches!(self, Self::Streaming)
    }

    pub(crate) fn reported_count(self, count: Option<u64>) -> Option<u64> {
        match self {
            Self::Streaming | Self::NativeCount => count,
            Self::UnknownCount => None,
        }
    }
}

/// Classify the count in the native command tag and whether rows can stream
/// before that tag arrives. This does not establish read-only semantics.
pub(crate) fn receipt(sql: &str) -> Receipt {
    use sqlparser::ast::{Expr, Statement, Value};
    use sqlparser::parser::Parser;

    let dialect = PostgreSqlDialect {};
    let Ok(tokens) = Tokenizer::new(&dialect, sql).tokenize() else {
        return Receipt::UnknownCount;
    };
    let first = tokens
        .iter()
        .find(|token| !matches!(token, Token::Whitespace(_) | Token::SemiColon));
    match first {
        Some(Token::LParen) => {}
        Some(Token::Word(word))
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("WITH") => {}
        Some(Token::Word(word))
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("EXPLAIN") => {}
        Some(Token::Word(word)) if word.quote_style.is_none() => {
            return match word.value.to_ascii_uppercase().as_str() {
                "SELECT" | "TABLE" | "VALUES" | "SHOW" => Receipt::Streaming,
                "INSERT" | "UPDATE" | "DELETE" | "MERGE" => Receipt::NativeCount,
                // Commands such as CREATE TABLE AS can execute a nested query
                // whose native tag counts only one part of the operation.
                _ => Receipt::UnknownCount,
            };
        }
        _ => return Receipt::UnknownCount,
    }
    let Ok(statements) = Parser::parse_sql(&dialect, sql) else {
        return Receipt::UnknownCount;
    };
    match statements.as_slice() {
        [Statement::Query(query)] => query_receipt(query, 0),
        [Statement::Explain { analyze: false, options, .. }]
            if options.as_ref().is_none_or(|options| {
                options.iter().all(|option| {
                    let option_name = &option.name.value;
                    option_name.eq_ignore_ascii_case("format")
                        || ((option_name.eq_ignore_ascii_case("analyze")
                            || option_name.eq_ignore_ascii_case("analyse"))
                            && matches!(&option.arg, Some(Expr::Value(value)) if value.value == Value::Boolean(false)))
                })
            }) => Receipt::Streaming,
        _ => Receipt::UnknownCount,
    }
}

fn query_receipt(query: &sqlparser::ast::Query, depth: u8) -> Receipt {
    use sqlparser::ast::SetExpr;

    if depth >= 32
        || query.with.as_ref().is_some_and(|with| {
            with.cte_tables
                .iter()
                .any(|cte| !query_receipt(&cte.query, depth + 1).can_stream())
        })
    {
        // CommandComplete only counts the outer command. A data-modifying
        // CTE can change more rows than that command returns or affects.
        return Receipt::UnknownCount;
    }
    match &*query.body {
        SetExpr::Query(query) => query_receipt(query, depth + 1),
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {
            Receipt::NativeCount
        }
        set if set_can_stream(set, depth + 1) => Receipt::Streaming,
        _ => Receipt::UnknownCount,
    }
}

fn set_can_stream(set: &sqlparser::ast::SetExpr, depth: u8) -> bool {
    use sqlparser::ast::SetExpr;
    depth < 32
        && match set {
            SetExpr::Select(_) | SetExpr::Table(_) | SetExpr::Values(_) => true,
            SetExpr::Query(query) => query_receipt(query, depth + 1).can_stream(),
            SetExpr::SetOperation { left, right, .. } => {
                set_can_stream(left, depth + 1) && set_can_stream(right, depth + 1)
            }
            SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {
                false
            }
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn can_stream(sql: &str) -> bool {
        receipt(sql).can_stream()
    }

    #[test]
    fn read_ctes_stream_and_writable_ctes_settle_before_paging() {
        assert!(can_stream("WITH n AS (SELECT 1) SELECT * FROM n"));
        assert!(!can_stream(
            "WITH n AS (DELETE FROM t RETURNING id) SELECT id FROM n"
        ));
        assert!(!can_stream(
            "WITH n AS (SELECT 1) INSERT INTO t SELECT * FROM n RETURNING id"
        ));
    }

    #[test]
    fn parenthesized_row_queries_preserve_receipt_classification() {
        assert!(can_stream("(SELECT 1) UNION ALL (VALUES (2))"));
        assert!(can_stream("((WITH n AS (SELECT 1) SELECT * FROM n))"));
        assert!(!can_stream(
            "(WITH n AS (INSERT INTO t VALUES (1) RETURNING id) SELECT id FROM n)"
        ));
    }

    #[test]
    fn explain_without_execution_streams_its_plan() {
        assert!(can_stream("EXPLAIN (ANALYZE FALSE, FORMAT TEXT) SELECT 1"));
        assert!(!can_stream("EXPLAIN ANALYZE UPDATE t SET a = 1"));
        assert!(!can_stream("EXPLAIN (ANALYZE TRUE) UPDATE t SET a = 1"));
        assert!(!can_stream("EXPLAIN (ANALYZE) UPDATE t SET a = 1"));
        assert!(!can_stream("EXPLAIN (ANALYSE TRUE) UPDATE t SET a = 1"));
        assert!(!can_stream("EXPLAIN (ANALYSE) UPDATE t SET a = 1"));
    }

    #[test]
    fn preserves_dollar_quotes_comments_and_unicode() {
        let sql = "SELECT '甲;';\n/* comment; */ SELECT $$乙;$$; -- a comment;\nSELECT E'\\'';";
        let statements = segments(sql).unwrap().unwrap();
        assert_eq!(
            statements,
            [
                "SELECT '甲;'",
                "\n/* comment; */ SELECT $$乙;$$",
                " -- a comment;\nSELECT E'\\''"
            ]
        );
    }

    #[test]
    fn sql_standard_routine_bodies_use_native_parsing() {
        assert!(
            segments("CREATE FUNCTION f() RETURNS int LANGUAGE SQL BEGIN ATOMIC SELECT 1; END;")
                .unwrap()
                .is_none()
        );
    }
}
