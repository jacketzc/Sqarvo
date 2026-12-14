//! SQL Server's admitted T-SQL subset and the native read-only proof.

use std::fmt::Write as _;
use std::ops::ControlFlow;

use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{ExecutionStart, Value as DriverValue};
use sqlparser::ast::{
    BinaryOperator, Distinct, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
    GroupByExpr, Ident, InTarget, JoinConstraint, JoinOperator, ObjectName, ObjectNamePart,
    OrderByKind, Query, Select, SelectFlavor, SelectItem, SelectItemQualifiedWildcardKind, SetExpr,
    Statement, TableAlias, TableFactor, TopQuantity, UnaryOperator, Value, Visit, Visitor,
    WildcardAdditionalOptions,
};
use sqlparser::dialect::MsSqlDialect;
use sqlparser::parser::Parser;

use super::{CheckedSql, fingerprint};

pub(crate) const DRIVER_ID: &str = "sqlserver";

pub(crate) fn unsupported() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "This SQL Server MCP operation is unavailable. Use metadata or a read-only query",
    )
}

fn violation(message: &'static str) -> Error {
    Error::failed_precondition(ErrorCode::MCP_READONLY_VIOLATION, message)
}

pub(crate) struct Readonly {
    pub(crate) checked: CheckedSql,
    tables: Vec<String>,
}

pub(crate) fn check(sql: &str) -> Result<Readonly> {
    if sql.len() > 64 * 1024
        || sql
            .chars()
            .any(|ch| ch.is_control() && !"\t\r\n".contains(ch))
    {
        return Err(violation(
            "SQL Server MCP SQL exceeds the supported input limits",
        ));
    }
    let statements = Parser::parse_sql(&MsSqlDialect {}, sql).map_err(|_| {
        Error::invalid_argument(
            ErrorCode::MCP_SQL_PARSE,
            "Failed to parse SQL Server query SQL",
        )
    })?;
    let [statement @ Statement::Query(query)] = statements.as_slice() else {
        return Err(violation("SQL Server MCP requires one read-only SELECT"));
    };
    let mut policy = SelectPolicy::default();
    if query.visit(&mut policy).is_break() {
        return Err(violation(
            "SQL Server MCP allows a restricted SELECT subset over local schema-qualified base tables",
        ));
    }
    // Forward only the validated AST rendering. Client comments, batch separators and
    // any syntax discarded by the parser never reach the native SQL interpreter.
    let sql = statement.to_string();
    if !matches!(Parser::parse_sql(&MsSqlDialect {}, &sql), Ok(rendered)
        if matches!(rendered.as_slice(), [Statement::Query(query)] if query.to_string() == sql))
    {
        return Err(violation(
            "SQL Server MCP could not preserve the validated SQL structure",
        ));
    }
    Ok(Readonly {
        checked: CheckedSql {
            sql,
            fingerprint: fingerprint::fingerprint_of(statement),
        },
        tables: policy.tables,
    })
}

#[derive(Default)]
struct SelectPolicy {
    tables: Vec<String>,
}

fn allow(condition: bool) -> ControlFlow<()> {
    if condition {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(())
    }
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 128
        && !name.starts_with(['#', '@'])
        && !name.chars().any(char::is_control)
}

fn ident(name: &Ident) -> bool {
    safe_name(&name.value)
        && match name.quote_style {
            // Exclude embedded closing brackets to keep AST rendering and T-SQL binding identical.
            Some('[') => !name.value.contains(']'),
            None => {
                let mut bytes = name.value.bytes();
                bytes
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == b'_')
                    && bytes.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
            }
            _ => false,
        }
}

fn name_parts(name: &ObjectName) -> Option<Vec<&Ident>> {
    name.0
        .iter()
        .map(|part| match part {
            ObjectNamePart::Identifier(name) if ident(name) => Some(name),
            _ => None,
        })
        .collect()
}

fn alias_ok(alias: Option<&TableAlias>) -> bool {
    alias.is_none_or(|alias| ident(&alias.name) && alias.columns.is_empty() && alias.at.is_none())
}

fn builtin(function: &Function) -> bool {
    let Some(parts) = name_parts(&function.name) else {
        return false;
    };
    let [name] = parts.as_slice() else {
        return false;
    };
    let FunctionArguments::List(args) = &function.args else {
        return false;
    };
    name.quote_style.is_none()
        && matches!(
            name.value.to_ascii_uppercase().as_str(),
            "ABS"
                | "AVG"
                | "COALESCE"
                | "COUNT"
                | "COUNT_BIG"
                | "LEN"
                | "LOWER"
                | "MAX"
                | "MIN"
                | "NULLIF"
                | "SUM"
                | "UPPER"
        )
        && !function.uses_odbc_syntax
        && matches!(function.parameters, FunctionArguments::None)
        && function.within_group.is_empty()
        && function.filter.is_none()
        && function.null_treatment.is_none()
        && function.over.is_none()
        && args.clauses.is_empty()
        && args.args.iter().all(|arg| {
            matches!(arg, FunctionArg::Unnamed(FunctionArgExpr::Expr(_)))
                || (matches!(arg, FunctionArg::Unnamed(FunctionArgExpr::Wildcard))
                    && (name.value.eq_ignore_ascii_case("count")
                        || name.value.eq_ignore_ascii_case("count_big")))
        })
}

impl Visitor for SelectPolicy {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        let Query {
            with,
            body,
            order_by,
            limit_clause,
            fetch,
            locks,
            for_clause,
            settings,
            format_clause,
            pipe_operators,
        } = query;
        allow(with.is_none()
            && matches!(body.as_ref(), SetExpr::Select(_))
            && limit_clause.is_none()
            && fetch.is_none()
            && locks.is_empty()
            && for_clause.is_none()
            && settings.is_none()
            && format_clause.is_none()
            && pipe_operators.is_empty()
            && order_by.as_ref().is_none_or(|order| {
                order.interpolate.is_none() && matches!(&order.kind, OrderByKind::Expressions(items)
                    if items.iter().all(|item| item.with_fill.is_none() && item.options.nulls_first.is_none()))
            }))
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        let Select {
            select_token: _,
            optimizer_hints,
            distinct,
            select_modifiers,
            top,
            top_before_distinct: _,
            projection,
            exclude,
            into,
            from,
            lateral_views,
            prewhere,
            selection: _,
            connect_by,
            group_by,
            cluster_by,
            distribute_by,
            sort_by,
            having: _,
            named_window,
            qualify,
            window_before_qualify: _,
            value_table_mode,
            flavor,
        } = select;
        allow(
            matches!(flavor, SelectFlavor::Standard)
                && optimizer_hints.is_empty()
                && matches!(distinct, None | Some(Distinct::Distinct))
                && select_modifiers.is_none()
                && top.as_ref().is_none_or(|top| {
                    !top.percent
                        && !top.with_ties
                        && match &top.quantity {
                            Some(TopQuantity::Constant(_)) => true,
                            Some(TopQuantity::Expr(Expr::Value(value))) => matches!(&value.value,
                        Value::Number(n, false) if n.parse::<u64>().is_ok()),
                            _ => false,
                        }
                })
                && exclude.is_none()
                && into.is_none()
                && lateral_views.is_empty()
                && prewhere.is_none()
                && connect_by.is_empty()
                && matches!(group_by, GroupByExpr::Expressions(_, modifiers) if modifiers.is_empty())
                && cluster_by.is_empty()
                && distribute_by.is_empty()
                && sort_by.is_empty()
                && named_window.is_empty()
                && qualify.is_none()
                && value_table_mode.is_none()
                && from.iter().flat_map(|table| &table.joins).all(|join| {
                    !join.global
                        && matches!(
                            &join.join_operator,
                            JoinOperator::Join(JoinConstraint::On(_))
                                | JoinOperator::Inner(JoinConstraint::On(_))
                                | JoinOperator::Left(JoinConstraint::On(_))
                                | JoinOperator::LeftOuter(JoinConstraint::On(_))
                        )
                })
                && projection.iter().all(|item| match item {
                    SelectItem::UnnamedExpr(_) => true,
                    SelectItem::ExprWithAlias { alias, .. } => ident(alias),
                    SelectItem::Wildcard(options) => plain_wildcard(options),
                    SelectItem::QualifiedWildcard(
                        SelectItemQualifiedWildcardKind::ObjectName(name),
                        options,
                    ) => {
                        plain_wildcard(options)
                            && name_parts(name).is_some_and(|parts| (1..=2).contains(&parts.len()))
                    }
                    _ => false,
                }),
        )
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        match factor {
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
            } if with_hints.is_empty()
                && partitions.is_empty()
                && index_directives.is_empty()
                && alias_ok(alias.as_ref()) =>
            {
                let Some(parts) = name_parts(name) else {
                    return ControlFlow::Break(());
                };
                let [schema, table] = parts.as_slice() else {
                    return ControlFlow::Break(());
                };
                if schema.value.eq_ignore_ascii_case("sys")
                    || schema.value.eq_ignore_ascii_case("information_schema")
                    || self.tables.len() == 16
                {
                    return ControlFlow::Break(());
                }
                self.tables.push(format!("{schema}.{table}"));
                ControlFlow::Continue(())
            }
            TableFactor::Derived {
                lateral: false,
                alias,
                sample: None,
                ..
            } => allow(alias_ok(alias.as_ref())),
            _ => ControlFlow::Break(()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        allow(match expr {
            Expr::Identifier(name) => ident(name),
            Expr::CompoundIdentifier(names) => names.len() <= 3 && names.iter().all(ident),
            Expr::Value(value) => match &value.value {
                Value::Number(..) | Value::Null => true,
                Value::SingleQuotedString(text) | Value::NationalStringLiteral(text) => {
                    !text.chars().any(char::is_control)
                }
                _ => false,
            },
            Expr::BinaryOp { op, .. } => matches!(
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
            ),
            Expr::UnaryOp { op, .. } => matches!(
                op,
                UnaryOperator::Plus | UnaryOperator::Minus | UnaryOperator::Not
            ),
            Expr::Nested(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
            | Expr::Between { .. }
            | Expr::Like { any: false, .. }
            | Expr::Exists { .. }
            | Expr::Subquery(_)
            | Expr::In {
                target: InTarget::List(_) | InTarget::Subquery(_),
                global: false,
                ..
            } => true,
            Expr::Function(function) => builtin(function),
            _ => false,
        })
    }
}

fn plain_wildcard(options: &WildcardAdditionalOptions) -> bool {
    let WildcardAdditionalOptions {
        wildcard_token: _,
        opt_ilike,
        opt_exclude,
        opt_except,
        opt_replace,
        opt_rename,
        opt_alias,
    } = options;
    opt_ilike.is_none()
        && opt_exclude.is_none()
        && opt_except.is_none()
        && opt_replace.is_none()
        && opt_rename.is_none()
        && opt_alias.is_none()
}

fn literal(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

pub(crate) fn sample_select(schema: &str, table: &str) -> Result<String> {
    if ![schema, table]
        .into_iter()
        .all(|name| safe_name(name) && !name.contains(']'))
    {
        return Err(violation("SQL Server MCP cannot verify this sample target"));
    }
    Ok(format!("SELECT * FROM [{schema}].[{table}]"))
}

impl Readonly {
    pub(crate) fn native_proof(&self, database: &str) -> Result<String> {
        if !safe_name(database) {
            return Err(Error::invalid_argument(
                ErrorCode::MCP_INVALID_ARGUMENT,
                "SQL Server MCP requires a valid database name",
            ));
        }
        let database = literal(database);
        let mut sql = format!(
            "SELECT CASE
             WHEN DB_ID() <= 4 OR DB_NAME() COLLATE Latin1_General_100_BIN2 <> {database}
                  OR DATALENGTH(DB_NAME()) <> DATALENGTH({database})
                  OR @@TRANCOUNT <> 0
                  OR NOT EXISTS (SELECT 1 FROM sys.databases WHERE database_id = DB_ID() AND is_read_only = 1)
                  OR ISNULL(CONVERT(nvarchar(60), DATABASEPROPERTYEX(DB_NAME(), 'Updateability')), '') <> 'READ_ONLY'
             THEN 1"
        );
        if !self.tables.is_empty() {
            sql.push_str(
                " WHEN ISNULL(HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'ALTER ANY SECURITY POLICY'), 0) <> 1 THEN 2",
            );
        }
        for table in &self.tables {
            // OBJECT_ID binds the exact native name in the same database where the SELECT will run.
            // Catalog visibility for all RLS predicates is required before interpreting absence.
            let _ = write!(
                sql,
                " WHEN NOT EXISTS (
                  SELECT 1 FROM sys.tables AS t
                  WHERE t.object_id = OBJECT_ID({}, 'U')
                    AND t.is_ms_shipped = 0 AND t.is_external = 0 AND t.is_filetable = 0
                    AND t.is_remote_data_archive_enabled = 0
                    AND NOT EXISTS (SELECT 1 FROM sys.security_predicates AS p
                        JOIN sys.security_policies AS s ON s.object_id = p.object_id
                        WHERE p.target_object_id = t.object_id AND s.is_enabled = 1)
                    AND NOT EXISTS (SELECT 1 FROM sys.columns AS c
                        LEFT JOIN sys.types AS ty ON ty.user_type_id = c.user_type_id
                        WHERE c.object_id = t.object_id AND (c.is_computed = 1 OR c.is_filestream = 1
                            OR ty.is_assembly_type = 1 OR ty.user_type_id IS NULL))
                    AND NOT EXISTS (SELECT 1 FROM sys.check_constraints AS k
                        WHERE k.parent_object_id = t.object_id)
                  ) THEN 3",
                literal(table)
            );
        }
        sql.push_str(" ELSE 0 END AS [sqarvo_readonly_proof]");
        Ok(sql)
    }
}

pub(crate) fn verify_native_proof(start: &ExecutionStart) -> Result<()> {
    let [statement] = start.statements.as_slice() else {
        return Err(violation(
            "SQL Server returned no verifiable read-only proof",
        ));
    };
    if statement.index != 0
        || !statement.has_result_set
        || !matches!(statement.columns.as_slice(), [column] if column.name == "sqarvo_readonly_proof")
    {
        return Err(violation(
            "SQL Server returned no verifiable read-only proof",
        ));
    }
    let value = start
        .first_batch
        .as_ref()
        .and_then(|batch| match batch.rows.as_slice() {
            [row] if batch.statement_index == statement.index && !batch.has_more => {
                match row.as_slice() {
                    [cell] if !cell.truncated => Some(&cell.value),
                    _ => None,
                }
            }
            _ => None,
        });
    match value {
        Some(DriverValue::Int(0)) => Ok(()),
        Some(DriverValue::Int(1)) => Err(violation(
            "SQL Server MCP requires the selected user database to be natively READ_ONLY with no open transaction",
        )),
        Some(DriverValue::Int(2)) => Err(violation(
            "SQL Server MCP could not verify visibility of all row-level security policies",
        )),
        Some(DriverValue::Int(3)) => Err(violation(
            "SQL Server MCP could not verify an ordinary local table without computed columns, CLR types, check constraints or enabled row-level security",
        )),
        _ => Err(violation(
            "SQL Server returned no verifiable read-only proof",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_local_selects_and_redacts_literals() {
        for sql in [
            "SELECT 1",
            "SELECT TOP (2) t.[id] FROM [sales].[orders] AS t WHERE t.id >= 1 ORDER BY t.id",
            "SELECT COUNT(*) FROM [sales].[orders]",
            "SELECT x.id FROM (SELECT id FROM sales.orders) AS x",
            "SELECT a.id FROM one.orders a INNER JOIN two.orders b ON a.id = b.id",
        ] {
            assert!(check(sql).is_ok(), "{sql}");
        }
        let checked = check("/* local */ SELECT N'O''Brien' AS label FROM [user].[a'b];").unwrap();
        assert!(!checked.checked.fingerprint.normalized.contains("Brien"));
        assert!(!checked.checked.sql.contains("/*"));
        let proof = checked.native_proof("work'archive").unwrap();
        assert!(proof.contains("N'work''archive'"));
        assert!(proof.contains("OBJECT_ID(N'[user].[a''b]', 'U')"));
        assert!(proof.contains("DATABASEPROPERTYEX"));
        assert!(proof.contains("ALTER ANY SECURITY POLICY"));
    }

    #[test]
    fn rejects_ambiguous_or_side_effecting_select_shapes() {
        for sql in [
            "SELECT id INTO dbo.new_table FROM dbo.orders",
            "SELECT NEXT VALUE FOR dbo.counter",
            "SELECT @x = id FROM dbo.orders",
            "SELECT @@VERSION",
            "SELECT * FROM dbo.orders WITH (UPDLOCK)",
            "SELECT * FROM (SELECT * FROM dbo.orders WITH (NOLOCK)) AS t",
            "SELECT * FROM other.dbo.orders",
            "SELECT * FROM elsewhere.other.dbo.orders",
            "SELECT * FROM dbo.[#temp]",
            "SELECT * FROM orders",
            "SELECT * FROM sys.objects",
            "SELECT * FROM dbo.fixture_function()",
            "SELECT dbo.fixture_function(id) FROM dbo.orders",
            "SELECT [COUNT](id) FROM dbo.orders",
            "SELECT * FROM dbo.orders; SELECT 2",
            "SELECT 1\nGO\nSELECT 2",
            "WITH rows AS (SELECT 1 AS id) SELECT * FROM rows",
            "SELECT 1 UNION SELECT 2",
            "SELECT * FROM dbo.orders OPTION (RECOMPILE)",
            "SELECT TOP (5) PERCENT * FROM dbo.orders",
        ] {
            assert!(check(sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn errors_do_not_echo_sql_and_missing_native_proof_is_rejected() {
        let error = check("SELECT 'fixture-marker")
            .err()
            .expect("reject malformed SQL");
        assert_eq!(error.code(), ErrorCode::MCP_SQL_PARSE);
        assert!(!error.message().contains("fixture-marker"));
        let error = verify_native_proof(&ExecutionStart::script_complete()).unwrap_err();
        assert_eq!(error.code(), ErrorCode::MCP_READONLY_VIOLATION);
    }
}
