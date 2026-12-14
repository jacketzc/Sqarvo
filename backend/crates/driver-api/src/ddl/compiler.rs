//! Shared dialect compilation and conservative native dependency vetting.

use sqarvo_common::{Error, ErrorCode, Result};

use super::{Action, Change, Column, Grammar, Inspection, Literal, Syntax, Table, postgresql};

fn invalid(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::MCP_INVALID_ARGUMENT, message)
}

fn unsupported(message: &'static str) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, message)
}

/// Validated executable SQL and its redacted audit rendering.
pub struct Compiled {
    /// Exact executable SQL.
    pub sql: String,
    /// SQL with literal defaults removed.
    pub redacted_sql: String,
}

/// Render and independently validate a single typed DDL statement.
pub fn compile(change: &Change, syntax: &Syntax) -> Result<Compiled> {
    let grammar = syntax.grammar;
    let namespace = namespace(change, grammar)?;
    if change.action().is_view() {
        return super::view::compile(change, syntax, namespace);
    }
    let delimiter = grammar.delimiter();
    let sql = render(change, syntax, namespace, &syntax.quote, false)?;

    // Independently quote the normalized identifiers for the reference AST.
    // Equality includes modifiers, options, column expressions, and all nested nodes.
    let reference = render(
        change,
        syntax,
        namespace,
        &|name| {
            format!(
                "{delimiter}{}{delimiter}",
                name.replace(delimiter, &format!("{delimiter}{delimiter}"))
            )
        },
        false,
    )?;
    let parse = |sql: &str| {
        sqlparser::parser::Parser::parse_sql(grammar.parser(), sql)
            .map_err(|_| unsupported("The generated DDL failed dialect AST validation"))
    };
    let actual = parse(&sql)?;
    let expected = parse(&reference)?;
    if actual.len() != 1
        || actual != expected
        || !expected_statement(change, grammar, namespace, &actual[0])
    {
        return Err(unsupported(
            "The generated DDL is outside the operation allowlist",
        ));
    }
    Ok(Compiled {
        sql,
        redacted_sql: render(change, syntax, namespace, &syntax.quote, true)?,
    })
}

pub(super) fn namespace(change: &Change, grammar: Grammar) -> Result<&str> {
    match (grammar, change.schema()) {
        (Grammar::Sqlite, None) if change.database == "main" => Ok(&change.database),
        (Grammar::MySql, None)
            if !matches!(
                change.database.as_str(),
                "information_schema" | "mysql" | "performance_schema" | "sys" | "sqarvo_guard"
            ) =>
        {
            Ok(&change.database)
        }
        (Grammar::PostgreSql, Some(schema))
            if postgresql::user_schema(schema) && postgresql::valid_change(change) =>
        {
            Ok(schema)
        }
        _ => Err(unsupported("The DDL target namespace is not supported")),
    }
}

fn expected_statement(
    change: &Change,
    grammar: Grammar,
    namespace: &str,
    statement: &sqlparser::ast::Statement,
) -> bool {
    use sqlparser::ast::{ObjectType, Statement};

    let table = [namespace, change.table.as_str()];
    match (change.action(), statement) {
        (Action::CreateTable { columns, .. }, Statement::CreateTable(create)) => {
            ast_name(&create.name, &table)
                && !create.temporary
                && !create.if_not_exists
                && create.columns.len() == columns.len()
                && create
                    .columns
                    .iter()
                    .zip(columns)
                    .all(|(actual, expected)| actual.name.value == expected.name)
                && ddl_table_shape(create, grammar)
        }
        (
            Action::CreateIndex {
                index,
                columns,
                unique,
            },
            Statement::CreateIndex(create),
        ) => {
            use sqlparser::ast::Expr;
            let (index_parts, table_parts): (&[&str], &[&str]) = match grammar {
                Grammar::Sqlite => (&[namespace, index], &[&change.table]),
                Grammar::MySql | Grammar::PostgreSql => (&[index], &table),
            };
            create.name.as_ref().is_some_and(|name| ast_name(name, index_parts))
                && ast_name(&create.table_name, table_parts)
                && create.unique == *unique && !create.if_not_exists
                && create.using.is_none() && create.predicate.is_none()
                && create.index_options.is_empty() && create.alter_options.is_empty()
                && create.columns.len() == columns.len()
                && create.columns.iter().zip(columns).all(|(actual, expected)| {
                    matches!(&actual.column.expr, Expr::Identifier(name) if name.value == *expected)
                })
        }
        (
            action,
            Statement::Drop {
                object_type,
                names,
                if_exists: false,
                cascade: false,
                restrict: false,
                purge: false,
                temporary: false,
                table: None,
            },
        ) => {
            let [name] = names.as_slice() else {
                return false;
            };
            match (action, object_type) {
                (Action::DropTable { .. }, ObjectType::Table) => ast_name(name, &table),
                (Action::DropIndex { index }, ObjectType::Index) if grammar != Grammar::MySql => {
                    ast_name(name, &[namespace, index])
                }
                _ => false,
            }
        }
        (action, Statement::AlterTable(alter)) => {
            ast_name(&alter.name, &table)
                && !alter.if_exists
                && alter.only == (grammar == Grammar::PostgreSql)
                && alter.location.is_none()
                && alter.on_cluster.is_none()
                && alter.table_type.is_none()
                && expected_alter(action, &alter.operations)
        }
        _ => false,
    }
}

pub(super) fn ast_name(name: &sqlparser::ast::ObjectName, expected: &[&str]) -> bool {
    name.0.len() == expected.len()
        && name.0.iter().zip(expected).all(|(part, expected)| {
            part.as_ident()
                .is_some_and(|ident| ident.value == *expected && ident.quote_style.is_some())
        })
}

fn expected_alter(action: &Action, operations: &[sqlparser::ast::AlterTableOperation]) -> bool {
    use sqlparser::ast::{AlterTableOperation as Alter, RenameTableNameKind};
    match (action, operations) {
        (
            Action::AddColumn { column },
            [
                Alter::AddColumn {
                    if_not_exists: false,
                    column_def,
                    column_position: None,
                    ..
                },
            ],
        ) => {
            use sqlparser::ast::ColumnOption;
            !column.identity
                && (column.nullable
                    || column
                        .default
                        .as_ref()
                        .is_some_and(|value| *value != Literal::Null))
                && column_def.name.value == column.name
                && column_def.options.len()
                    == usize::from(!column.nullable) + usize::from(column.default.is_some())
                && column_def
                    .options
                    .iter()
                    .all(|option| match &option.option {
                        ColumnOption::NotNull => !column.nullable,
                        ColumnOption::Default(value) => column.default.is_some() && literal(value),
                        _ => false,
                    })
        }
        (
            Action::DropColumn { column_name },
            [
                Alter::DropColumn {
                    column_names,
                    if_exists: false,
                    drop_behavior: None,
                    ..
                },
            ],
        ) => matches!(column_names.as_slice(), [name] if name.value == *column_name),
        (
            Action::RenameColumn {
                column_name,
                new_name,
            },
            [
                Alter::RenameColumn {
                    old_column_name,
                    new_column_name,
                },
            ],
        ) => old_column_name.value == *column_name && new_column_name.value == *new_name,
        (
            Action::RenameTable { new_table },
            [
                Alter::RenameTable {
                    table_name: RenameTableNameKind::To(name),
                },
            ],
        ) => ast_name(name, &[new_table]),
        (Action::DropIndex { index }, [Alter::DropIndex { name }]) => name.value == *index,
        _ => false,
    }
}

fn render(
    change: &Change,
    syntax: &Syntax,
    namespace: &str,
    quote: &dyn Fn(&str) -> String,
    redact: bool,
) -> Result<String> {
    let grammar = syntax.grammar;
    let namespace = quote(namespace);
    let table = quote(&change.table);
    let qualified = format!("{namespace}.{table}");
    let alter = if grammar == Grammar::PostgreSql {
        "ALTER TABLE ONLY"
    } else {
        "ALTER TABLE"
    };
    let key = |columns: &[String]| {
        columns
            .iter()
            .map(|name| quote(name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let column_sql = |column| render_column(column, syntax, quote, redact);
    let sql = match change.action() {
        Action::CreateTable {
            columns,
            primary_key,
            unique_constraints,
            ..
        } => {
            let mut definitions = columns.iter().map(column_sql).collect::<Result<Vec<_>>>()?;
            if !(primary_key.is_empty()
                || syntax.inline_identity && columns.iter().any(|column| column.identity))
            {
                definitions.push(format!("PRIMARY KEY ({})", key(primary_key)));
            }
            definitions.extend(
                unique_constraints
                    .iter()
                    .map(|columns| format!("UNIQUE ({})", key(columns))),
            );
            format!(
                "CREATE TABLE {qualified} ({}){}",
                definitions.join(", "),
                syntax.table_suffix
            )
        }
        Action::AddColumn { column } => {
            format!("{alter} {qualified} ADD COLUMN {}", column_sql(column)?)
        }
        Action::DropColumn { column_name } => {
            format!("{alter} {qualified} DROP COLUMN {}", quote(column_name))
        }
        Action::RenameColumn {
            column_name,
            new_name,
        } => format!(
            "{alter} {qualified} RENAME COLUMN {} TO {}",
            quote(column_name),
            quote(new_name)
        ),
        Action::RenameTable { new_table } => {
            format!("{alter} {qualified} RENAME TO {}", quote(new_table))
        }
        Action::DropTable { .. } => format!("DROP TABLE {qualified}"),
        Action::CreateIndex {
            index,
            columns,
            unique,
        } => {
            let modifier = if *unique { "UNIQUE " } else { "" };
            let index = quote(index);
            let target = match grammar {
                Grammar::Sqlite => format!("{namespace}.{index} ON {table}"),
                Grammar::MySql | Grammar::PostgreSql => format!("{index} ON {qualified}"),
            };
            format!("CREATE {modifier}INDEX {target} ({})", key(columns))
        }
        Action::DropIndex { index } => {
            let index = quote(index);
            match grammar {
                Grammar::Sqlite | Grammar::PostgreSql => format!("DROP INDEX {namespace}.{index}"),
                Grammar::MySql => format!("ALTER TABLE {qualified} DROP INDEX {index}"),
            }
        }
        _ => return Err(unsupported("Unsupported table schema action")),
    };
    if sql.len() > 16 * 1024 {
        return Err(invalid("The generated DDL exceeds the size limit"));
    }
    Ok(sql)
}

fn render_column(
    column: &Column,
    syntax: &Syntax,
    quote: &dyn Fn(&str) -> String,
    redact: bool,
) -> Result<String> {
    let mut result = format!(
        "{} {}",
        quote(&column.name),
        (syntax.column_type)(&column.kind)
    );
    if !column.nullable {
        result.push_str(" NOT NULL");
    }
    if column.identity {
        result.push_str((syntax.identity)(&column.kind).ok_or_else(|| {
            unsupported("The driver does not support auto-increment for this column")
        })?);
    }
    if let Some(default) = &column.default {
        result.push_str(" DEFAULT ");
        result.push_str(&literal_sql(default, syntax.grammar, redact));
    }
    Ok(result)
}

fn literal_sql(default: &Literal, grammar: Grammar, redact: bool) -> String {
    if redact {
        return "?".into();
    }
    match default {
        Literal::Null => "NULL".into(),
        Literal::Boolean(value) if grammar == Grammar::PostgreSql => {
            if *value { "TRUE" } else { "FALSE" }.into()
        }
        Literal::Boolean(value) => u8::from(*value).to_string(),
        Literal::Integer(value) => value.to_string(),
        Literal::Decimal(value) => value.clone(),
        Literal::Text(value) => {
            let text = value.replace('\'', "''");
            match grammar {
                Grammar::Sqlite => format!("'{text}'"),
                Grammar::MySql => format!("'{}'", text.replace('\\', "\\\\")),
                // E strings have the same meaning for any standard_conforming_strings setting.
                Grammar::PostgreSql => format!("E'{}'", text.replace('\\', "\\\\")),
            }
        }
    }
}

/// A no-op is decided from the validated live snapshot, before dispatch.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Dispatch the checked statement.
    Apply,
    /// A conditional creation is a verified no-op.
    AlreadyExists,
    /// A conditional removal is a verified no-op.
    AlreadyAbsent,
}

fn occupied() -> Error {
    Error::failed_precondition(
        ErrorCode::MCP_INVALID_ARGUMENT,
        "The requested DDL object name is already in use",
    )
}

fn check_additive_inspection(change: &Change, inspection: &Inspection) -> Result<Effect> {
    match change.action() {
        Action::CreateTable {
            if_not_exists: true,
            ..
        } if inspection.destination_exists => Ok(Effect::AlreadyExists),
        Action::CreateTable { .. } if inspection.destination_exists => Err(occupied()),
        Action::AddColumn { column }
            if inspection.table.as_ref().is_some_and(|table| {
                table
                    .columns
                    .iter()
                    .any(|existing| existing.name.eq_ignore_ascii_case(&column.name))
            }) =>
        {
            Err(occupied())
        }
        Action::CreateTable { .. } | Action::AddColumn { .. } => Ok(Effect::Apply),
        _ => Err(unsupported("The driver did not verify this schema change")),
    }
}

/// Check live driver evidence against the typed change.
pub fn check_inspection(
    change: &Change,
    inspection: &Inspection,
    syntax: &Syntax,
) -> Result<Effect> {
    let grammar = syntax.grammar;
    namespace(change, grammar)?;
    if change.action().is_view() {
        return super::view::check_inspection(change, inspection);
    }
    if inspection.native_additive {
        if grammar == Grammar::PostgreSql {
            return Err(unverified());
        }
        return check_additive_inspection(change, inspection);
    }
    let table = match (change.action(), inspection.table.as_ref()) {
        (
            Action::CreateTable {
                if_not_exists: true,
                ..
            },
            Some(_),
        ) => {
            return Ok(Effect::AlreadyExists);
        }
        (Action::CreateTable { .. }, Some(_)) => return Err(occupied()),
        (Action::CreateTable { .. }, None) if inspection.destination_exists => {
            return Err(occupied());
        }
        (Action::CreateTable { .. }, None) if inspection.dependencies_known => {
            return Ok(Effect::Apply);
        }
        (Action::CreateTable { .. }, None) => return Err(unverified()),
        (Action::DropTable { if_exists: true }, None) if !inspection.destination_exists => {
            return Ok(Effect::AlreadyAbsent);
        }
        (_, Some(table)) => table,
        (_, None) => return Err(missing()),
    };
    if !inspection.dependencies_known || !ordinary_definition(&table.definition, grammar) {
        return Err(unverified());
    }
    check_existing_table(
        change.action(),
        table,
        inspection.destination_exists,
        grammar,
    )?;
    Ok(Effect::Apply)
}

fn unverified() -> Error {
    unsupported("Could not verify the DDL target schema or dependencies")
}

fn missing() -> Error {
    Error::not_found(
        ErrorCode::MCP_INVALID_ARGUMENT,
        "The DDL target object does not exist",
    )
}

fn check_existing_table(
    action: &Action,
    table: &Table,
    destination_exists: bool,
    grammar: Grammar,
) -> Result<()> {
    let same_name = |left: &str, right: &str| {
        if grammar.exact_identifiers() {
            left == right
        } else {
            left.eq_ignore_ascii_case(right)
        }
    };
    let column = |name: &str| {
        table
            .columns
            .iter()
            .find(|column| same_name(&column.name, name))
    };
    match action {
        Action::AddColumn { column: added } if column(&added.name).is_some() => {
            return Err(occupied());
        }
        Action::DropColumn { column_name } => {
            let target = column(column_name).ok_or_else(missing)?;
            if table.columns.len() <= 1
                || target.primary_key != 0
                || table.indexes.iter().any(|index| {
                    index
                        .columns
                        .iter()
                        .any(|name| same_name(name, column_name))
                })
            {
                return Err(unverified());
            }
        }
        Action::RenameColumn {
            column_name,
            new_name,
        } => {
            column(column_name).ok_or_else(missing)?;
            if column(new_name).is_some() {
                return Err(occupied());
            }
        }
        Action::RenameTable { .. } if destination_exists => return Err(occupied()),
        Action::CreateIndex { columns, .. } => {
            if destination_exists {
                return Err(occupied());
            }
            for name in columns {
                column(name).ok_or_else(missing)?;
            }
        }
        Action::DropIndex { index } => {
            let index = table
                .indexes
                .iter()
                .find(|entry| same_name(&entry.name, index))
                .ok_or_else(missing)?;
            if !index.independent || index.unique {
                return Err(unverified());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Check the definition's syntax against the supported ordinary table shape.
/// The physical driver supplies separate evidence for catalog features and
/// dependencies that a reconstructed definition may omit.
pub fn ordinary_definition(sql: &str, grammar: Grammar) -> bool {
    use sqlparser::ast::Statement;
    use sqlparser::parser::Parser;
    let Ok(statements) = Parser::parse_sql(grammar.parser(), sql) else {
        return false;
    };
    let [Statement::CreateTable(table)] = statements.as_slice() else {
        return false;
    };
    ddl_table_shape(table, grammar)
}

fn literal(expr: &sqlparser::ast::Expr) -> bool {
    use sqlparser::ast::{Expr, UnaryOperator, Value};

    match expr {
        Expr::Value(_) => true,
        Expr::Nested(value) => literal(value),
        Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            expr,
        } => {
            matches!(expr.as_ref(), Expr::Value(value) if matches!(&value.value, Value::Number(..)))
        }
        _ => false,
    }
}

fn ddl_table_shape(table: &sqlparser::ast::CreateTable, grammar: Grammar) -> bool {
    use sqlparser::ast::{ColumnOption, CreateTableOptions, Expr, GeneratedAs, TableConstraint};

    let postgresql = grammar == Grammar::PostgreSql;

    !table.temporary
        && !table.external
        && !table.or_replace
        && table.query.is_none()
        && table.like.is_none()
        && table.partition_by.is_none()
        && (!postgresql
            || (!table.unlogged
                && table.inherits.is_none()
                && table.partition_of.is_none()
                && table.table_options == CreateTableOptions::None))
        && table.constraints.iter().all(|constraint| {
            matches!(
                constraint,
                TableConstraint::PrimaryKey(_)
                    | TableConstraint::Unique(_)
                    | TableConstraint::Index(_)
            )
        })
        && table
            .columns
            .iter()
            .flat_map(|column| &column.options)
            .all(|option| match &option.option {
                ColumnOption::Null
                | ColumnOption::NotNull
                | ColumnOption::PrimaryKey(_)
                | ColumnOption::Unique(_)
                | ColumnOption::Collation(_)
                | ColumnOption::Comment(_)
                | ColumnOption::CharacterSet(_) => true,
                ColumnOption::Default(Expr::Cast {
                    expr, format: None, ..
                }) if postgresql => literal(expr),
                ColumnOption::Default(value) => literal(value),
                ColumnOption::Generated {
                    generated_as: GeneratedAs::Always | GeneratedAs::ByDefault,
                    sequence_options: Some(options),
                    generation_expr: None,
                    generation_expr_mode: None,
                    generated_keyword: true,
                } if postgresql => options.is_empty(),
                ColumnOption::DialectSpecific(tokens) => {
                    tokens.len() == 1
                        && matches!(
                            tokens[0].to_string().as_str(),
                            "AUTO_INCREMENT" | "AUTOINCREMENT"
                        )
                }
                _ => false,
            })
}
