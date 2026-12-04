//! Bounded data preview and the conservative SQL subset shared by its drivers.

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqarvo_common::{Error, ErrorCode, Result};
use sqlparser::ast::{
    BinaryOperator, Expr, LimitClause, Query, Select, SetExpr, Statement, TableFactor, Value,
    Visit, Visitor,
};
use sqlparser::dialect::{Dialect, MySqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};

use crate::{ColumnMeta, Row};

/// The accepted result prefix.
pub const MAX_ROWS: usize = 100;
/// Upper bound on the accepted payload, including conservative per-cell overhead.
pub const MAX_BYTES: usize = 1024 * 1024;
/// Maximum result column count.
pub const MAX_COLUMNS: usize = 128;
/// Maximum draft query input.
pub const MAX_SQL_BYTES: usize = 16 * 1024;
/// Target wall-clock read budget. Each driver also enforces native limits.
pub const TIME_BUDGET: Duration = Duration::from_secs(5);

/// Preview work owned by one registered structure session.
pub struct Request {
    /// Exact catalog already selected on that physical session.
    pub catalog: String,
    /// Immutable query definition submitted for this request.
    pub sql: String,
    /// Cooperative cancellation requested by the authenticated caller.
    pub cancelled: Arc<AtomicBool>,
}

impl Request {
    /// Whether the caller requested a stop.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Driver-observed end of the bounded read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Native query finished with no additional rows.
    Complete,
    /// Another row existed beyond the accepted row budget.
    RowLimit,
    /// The next row would exceed the accepted payload budget.
    ByteLimit,
    /// Execution was prevented or interrupted by the user's stop request.
    Cancelled,
    /// The database or driver stopped the read at its time budget.
    TimedOut,
}

/// A bounded set of complete rows and observed native metadata.
pub struct Output {
    /// Real result columns, absent until the engine establishes them.
    pub columns: Option<Vec<ColumnMeta>>,
    /// Complete accepted rows in execution order.
    pub rows: Vec<Row>,
    /// Actual settlement of this read.
    pub state: State,
    /// Verified physical table names within the request catalog.
    pub source_tables: Vec<String>,
}

impl Output {
    /// Terminal state before a result set was available.
    pub const fn empty(state: State) -> Self {
        Self {
            columns: None,
            rows: Vec::new(),
            state,
            source_tables: Vec::new(),
        }
    }
}

/// SQL dialect chosen by the physical driver and confirmed session mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// SQLite's bundled engine.
    Sqlite,
    /// MariaDB's verified default quoting and string mode.
    MariaDb,
}

/// A syntactically named table source that still needs native verification.
#[derive(PartialEq, Eq)]
pub struct Source {
    /// Unquoted identifier in the request's catalog.
    pub name: String,
    /// Optional statement alias required when locking this source.
    pub alias: Option<String>,
}

/// A syntactically valid query candidate. Native source and execution guards
/// are still required before dispatch.
pub struct Checked<'a> {
    /// Original SQL, with a verified MariaDB result cap when necessary.
    pub sql: Cow<'a, str>,
    /// Sources to validate on the physical session.
    pub sources: Vec<Source>,
    /// CTE names allowed as native authorization contexts on SQLite.
    pub ctes: Vec<String>,
}

/// Safe generic refusal without echoing user SQL or identifiers.
pub fn unsupported() -> Error {
    Error::unsupported(
        ErrorCode::from_static("view_preview.unsupported"),
        "The database cannot verify this query for a read-only view preview",
    )
}

/// Capacity failure without returning an incomplete row or fake metadata.
pub fn limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::from_static("view_preview.limit"),
        "The view preview exceeds the allowed result dimensions",
    )
}

/// Native scalar/aggregate names permitted by the preview subset.
pub fn builtin(name: &str) -> bool {
    [
        "abs",
        "avg",
        "coalesce",
        "count",
        "ifnull",
        "length",
        "lower",
        "max",
        "min",
        "nullif",
        "round",
        "substr",
        "substring",
        "sum",
        "trim",
        "upper",
        "like",
    ]
    .iter()
    .any(|known| name.eq_ignore_ascii_case(known))
}

/// Verify single-statement syntax and derive the target-local source set.
pub fn check(request: &Request, flavor: Flavor) -> Result<Checked<'_>> {
    check_sql(&request.sql, &request.catalog, flavor)
}

/// Check whether a native view's extracted body fits the local preview grammar.
/// Required source and permissions are still evaluated on dispatch.
pub fn check_sql<'a>(sql: &'a str, catalog: &str, flavor: Flavor) -> Result<Checked<'a>> {
    let (dialect, ascii_case): (&dyn Dialect, bool) = match flavor {
        Flavor::Sqlite => (&SQLiteDialect {}, true),
        Flavor::MariaDb => (&MySqlDialect {}, false),
    };
    let sql = sql.trim();
    let sql = sql.strip_suffix(';').unwrap_or(sql).trim_end();
    if sql.is_empty() || sql.len() > MAX_SQL_BYTES {
        return Err(limit());
    }
    if catalog.is_empty()
        || catalog.len() > 256
        || catalog.chars().any(char::is_control)
        || sql
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || (flavor == Flavor::MariaDb && sql.contains('\\'))
    {
        return Err(unsupported());
    }
    let tokens = Tokenizer::new(dialect, sql)
        .tokenize()
        .map_err(|_| unsupported())?;
    if tokens.iter().any(|token| match token {
        Token::SemiColon
        | Token::AtSign
        | Token::Assignment
        | Token::Placeholder(_)
        | Token::Whitespace(
            Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
        ) => true,
        Token::Word(word) if word.quote_style.is_none() => word.value.starts_with('@'),
        _ => false,
    }) {
        return Err(unsupported());
    }
    let statements = Parser::parse_sql(dialect, sql).map_err(|_| unsupported())?;
    let [Statement::Query(query)] = statements.as_slice() else {
        return Err(unsupported());
    };
    let mut validator = Validator {
        catalog,
        ascii_case,
        sources: Vec::new(),
        ctes: Vec::new(),
    };
    if query.visit(&mut validator).is_break() {
        return Err(unsupported());
    }
    let sql = if flavor == Flavor::MariaDb {
        cap_maria(sql, query, dialect)?
    } else {
        Cow::Borrowed(sql)
    };
    Ok(Checked {
        sql,
        sources: validator.sources,
        ctes: validator.ctes,
    })
}

fn cap_maria<'a>(sql: &'a str, query: &Query, dialect: &dyn Dialect) -> Result<Cow<'a, str>> {
    let cap = MAX_ROWS + 1;
    let mut expected = query.clone();
    if let Some(limit) = &mut expected.limit_clause {
        let expr = match limit {
            LimitClause::LimitOffset {
                limit: Some(value),
                limit_by,
                ..
            } if limit_by.is_empty() => value,
            LimitClause::OffsetCommaLimit { limit, .. } => limit,
            LimitClause::LimitOffset { .. } => return Err(unsupported()),
        };
        let Expr::Value(value) = expr else {
            return Err(unsupported());
        };
        let Value::Number(number, false) = &value.value else {
            return Err(unsupported());
        };
        if number.parse::<u64>().map_err(|_| unsupported())? <= cap as u64 {
            return Ok(Cow::Borrowed(sql));
        }
        // Edit just the verified integer token, keeping the original projection,
        // ordering, and offset (including MariaDB's comma-style OFFSET).
        let start = source_offset(sql, value.span.start).ok_or_else(unsupported)?;
        let end = start + number.len();
        if sql.get(start..end) != Some(number) {
            return Err(unsupported());
        }
        let mut capped = sql.to_owned();
        capped.replace_range(start..end, &cap.to_string());
        value.value = Value::Number(cap.to_string(), false);
        let statements = Parser::parse_sql(dialect, &capped).map_err(|_| unsupported())?;
        if !matches!(statements.as_slice(), [Statement::Query(actual)] if **actual == expected) {
            return Err(unsupported());
        }
        return Ok(Cow::Owned(capped));
    }
    // Adding an outer cap to the parsed result preserves the original projection,
    // ORDER BY, and expression text. Decline syntax that does not round-trip.
    let capped = format!("{sql}\nLIMIT {cap}");
    let statements = Parser::parse_sql(dialect, &capped).map_err(|_| unsupported())?;
    let [Statement::Query(actual)] = statements.as_slice() else {
        return Err(unsupported());
    };
    let mut original = actual.as_ref().clone();
    let limit = original.limit_clause.take();
    if limit.is_none() || &original != query {
        return Err(unsupported());
    }
    Ok(Cow::Owned(capped))
}

fn source_offset(sql: &str, location: sqlparser::tokenizer::Location) -> Option<usize> {
    let before = usize::try_from(location.line.checked_sub(1)?).ok()?;
    let column = usize::try_from(location.column.checked_sub(1)?).ok()?;
    let prefix = sql
        .split_inclusive('\n')
        .take(before)
        .map(str::len)
        .sum::<usize>();
    let (offset, _) = sql.get(prefix..)?.char_indices().nth(column)?;
    Some(prefix + offset)
}

struct Validator<'a> {
    catalog: &'a str,
    ascii_case: bool,
    sources: Vec<Source>,
    ctes: Vec<String>,
}

fn query_expression(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(_) | SetExpr::Query(_) => true,
        SetExpr::SetOperation { left, right, .. } => {
            query_expression(left) && query_expression(right)
        }
        _ => false,
    }
}

impl Visitor for Validator<'_> {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        allowed(matches!(statement, Statement::Query(_)))
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                if !valid_name(&cte.alias.name.value) || self.ctes.len() == 32 {
                    return ControlFlow::Break(());
                }
                self.ctes.push(cte.alias.name.value.clone());
            }
        }
        allowed(
            query_expression(&query.body)
                && (self.ascii_case || query.with.is_none())
                && query.locks.is_empty()
                && query.for_clause.is_none()
                && query.settings.is_none()
                && query.format_clause.is_none()
                && query.pipe_operators.is_empty()
                && query.fetch.is_none(),
        )
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        allowed(
            select.into.is_none()
                && select.optimizer_hints.is_empty()
                && select.select_modifiers.is_none()
                && select.top.is_none()
                && select.connect_by.is_empty()
                && select.lateral_views.is_empty()
                && select.prewhere.is_none(),
        )
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        match factor {
            TableFactor::Derived {
                lateral: false,
                sample: None,
                ..
            } => ControlFlow::Continue(()),
            TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                with_ordinality: false,
                partitions,
                json_path: None,
                sample: None,
                index_directives,
                inheritance: None,
            } if with_hints.is_empty() && partitions.is_empty() && index_directives.is_empty() => {
                let source = match name.0.as_slice() {
                    [table] => table.as_ident(),
                    [scope, table]
                        if scope.as_ident().is_some_and(|scope| {
                            scope.value == self.catalog
                                || (self.ascii_case
                                    && scope.value.eq_ignore_ascii_case(self.catalog))
                        }) =>
                    {
                        table.as_ident()
                    }
                    _ => None,
                };
                let Some(source) = source.filter(|identifier| valid_name(&identifier.value)) else {
                    return ControlFlow::Break(());
                };
                if alias.as_ref().is_some_and(|alias| {
                    !valid_name(&alias.name.value) || !alias.columns.is_empty()
                }) {
                    return ControlFlow::Break(());
                }
                let source = Source {
                    name: source.value.clone(),
                    alias: alias.as_ref().map(|a| a.name.value.clone()),
                };
                if self.sources.contains(&source) {
                    return ControlFlow::Continue(());
                }
                if self.sources.len() >= 8 {
                    return ControlFlow::Break(());
                }
                self.sources.push(source);
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break(()),
        }
    }

    fn pre_visit_expr(&mut self, expression: &Expr) -> ControlFlow<()> {
        let ok = match expression {
            // The same spelling can select a stored routine in MariaDB. SQLite
            // additionally verifies native authorizer callbacks.
            Expr::Function(function) => {
                self.ascii_case
                    && matches!(function.name.0.as_slice(), [name] if name.as_ident()
                .is_some_and(|name| name.quote_style.is_none() && builtin(&name.value)))
            }
            Expr::BinaryOp { op, .. } => *op != BinaryOperator::Assignment,
            Expr::Identifier(_)
            | Expr::CompoundIdentifier(_)
            | Expr::Value(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
            | Expr::IsFalse(_)
            | Expr::IsTrue(_)
            | Expr::UnaryOp { .. }
            | Expr::Nested(_)
            | Expr::Between { .. }
            | Expr::In { .. }
            | Expr::Like { .. }
            | Expr::Cast { .. }
            | Expr::Case { .. }
            | Expr::Exists { .. }
            | Expr::Subquery(_)
            | Expr::Wildcard(_)
            | Expr::QualifiedWildcard(..) => true,
            _ => false,
        };
        allowed(ok)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

fn allowed(ok: bool) -> ControlFlow<()> {
    if ok {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(())
    }
}
