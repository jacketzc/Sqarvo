//! Compilation of strictly scoped ordinary view changes.

use sqarvo_common::{Error, ErrorCode, Result};
use sqlparser::ast::{
    CreateTableOptions, CreateView, CreateViewAlgorithm, CreateViewParams, Expr, GranteeName,
    GroupByExpr, ObjectName, Query, SetExpr, SqlOption, Statement, TableFactor, Value, Visit,
    Visitor,
};
use sqlparser::dialect::{Dialect, MySqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};
use std::ops::ControlFlow;

use super::compiler::{Compiled, Effect};
use super::{Action, Change, Grammar, Inspection, Syntax};
use crate::schema::{MAX_GROUP_ITEMS, SchemaKind, Snapshot, unsupported};
use crate::view_preview::{self, Flavor, Source};

pub(super) fn check_inspection(change: &Change, inspection: &Inspection) -> Result<Effect> {
    match (change.action(), inspection.view_exists) {
        (Action::DropView, Some(true)) if inspection.dependencies_known => Ok(Effect::Apply),
        (Action::CreateView { .. }, Some(false)) | (Action::AlterView { .. }, Some(true))
            if !inspection.destination_exists && inspection.dependencies_known =>
        {
            Ok(Effect::Apply)
        }
        _ => Err(crate::schema::unsupported()),
    }
}

fn invalid() -> Error {
    Error::invalid_argument(
        ErrorCode::CONFIG_INVALID,
        "A view definition must be one supported SELECT query",
    )
}

fn query_body(input: &str) -> &str {
    let input = input.trim();
    input.strip_suffix(';').unwrap_or(input).trim_end()
}

fn checked_query(sql: &str, dialect: &dyn Dialect, mysql: bool) -> Result<Box<Query>> {
    if sql.is_empty()
        || sql.len() > 16 * 1024
        || sql
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || (mysql && sql.contains('\\'))
    {
        return Err(invalid());
    }
    let tokens = Tokenizer::new(dialect, sql)
        .tokenize()
        .map_err(|_| invalid())?;
    if tokens.iter().any(|token| match token {
        Token::SemiColon | Token::AtSign | Token::Assignment | Token::Placeholder(_) => true,
        // MariaDB and the parser disagree about some comment forms. In particular,
        // an executable comment must never become part of generated DDL.
        Token::Whitespace(
            Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
        ) => mysql,
        Token::Word(word) if word.quote_style.is_none() => [
            "INTO",
            "OUTFILE",
            "DUMPFILE",
            "PROCEDURE",
            "INSERT",
            "UPDATE",
            "DELETE",
            "REPLACE",
            "DROP",
            "ALTER",
            "CREATE",
            "LOCK",
            "UNLOCK",
            "RETURNING",
        ]
        .iter()
        .any(|keyword| word.value.eq_ignore_ascii_case(keyword) || word.value.starts_with('@')),
        _ => false,
    }) {
        return Err(invalid());
    }
    let Ok(mut statements) = Parser::parse_sql(dialect, sql) else {
        return Err(invalid());
    };
    match statements.pop() {
        Some(Statement::Query(query))
            if statements.is_empty() && select_expression(&query.body) =>
        {
            Ok(query)
        }
        _ => Err(invalid()),
    }
}

fn select_expression(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(select) => select.into.is_none(),
        SetExpr::Query(query) => query.locks.is_empty() && select_expression(&query.body),
        SetExpr::SetOperation { left, right, .. } => {
            select_expression(left) && select_expression(right)
        }
        _ => false,
    }
}

pub(super) fn compile(change: &Change, syntax: &Syntax, namespace: &str) -> Result<Compiled> {
    let grammar = syntax.grammar;
    let dialect = grammar.parser();
    let mysql = grammar == Grammar::MySql;
    let target = format!(
        "{}.{}",
        (syntax.quote)(namespace),
        (syntax.quote)(&change.table)
    );
    let (sql, redacted_sql) = match change.action() {
        Action::CreateView { query } => {
            let prefix = if mysql {
                "CREATE SQL SECURITY INVOKER VIEW"
            } else {
                "CREATE VIEW"
            };
            return compile_definition(
                query,
                grammar,
                prefix,
                &target,
                &[namespace, &change.table],
                false,
                (grammar == Grammar::PostgreSql).then_some(true),
            );
        }
        Action::DropView if !mysql => {
            let sql = format!("DROP VIEW {target}");
            let parsed = Parser::parse_sql(dialect, &sql).map_err(|_| invalid())?;
            if !matches!(parsed.as_slice(), [drop] if drops_target(drop, &[namespace, &change.table]))
            {
                return Err(invalid());
            }
            (sql.clone(), sql)
        }
        _ => return Err(crate::schema::unsupported()),
    };
    Ok(Compiled { sql, redacted_sql })
}

fn compile_definition(
    query: &str,
    grammar: Grammar,
    prefix: &str,
    target: &str,
    name: &[&str],
    replace: bool,
    invoker: Option<bool>,
) -> Result<Compiled> {
    let body = query_body(query);
    let dialect = grammar.parser();
    let validated = checked_query(body, dialect, grammar == Grammar::MySql)?;
    if grammar == Grammar::PostgreSql
        && (body.contains('\\') || validated.visit(&mut PostgreSqlViewQuery).is_break())
    {
        return Err(invalid());
    }
    let options = match invoker {
        Some(true) => " WITH (security_invoker = true)",
        Some(false) => " WITH (security_invoker = false)",
        None => "",
    };
    let head = format!("{prefix} {target}{options} AS");
    let sql = format!("{head}\n{body}");
    if sql.len() > 16 * 1024 {
        return Err(invalid());
    }
    let parsed = Parser::parse_sql(dialect, &sql).map_err(|_| invalid())?;
    if !matches!(parsed.as_slice(), [Statement::CreateView(view)]
        if view.or_replace == replace && !view.or_alter && !view.temporary && !view.if_not_exists
            && super::compiler::ast_name(&view.name, name)
            && postgresql_invoker(&view.options) == Ok(invoker)
            && view.columns.is_empty() && view.query == validated)
    {
        return Err(invalid());
    }
    Ok(Compiled {
        sql,
        redacted_sql: format!("{head} …"),
    })
}

struct PostgreSqlViewQuery;

impl Visitor for PostgreSqlViewQuery {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if query.locks.is_empty() && select_expression(&query.body) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        match relation.0.as_slice() {
            [name] if name.as_ident().is_some() => ControlFlow::Continue(()),
            [schema, name]
                if name.as_ident().is_some()
                    && schema.as_ident().is_some_and(|id| {
                        let schema = id.value.to_ascii_lowercase();
                        schema != "pg_temp" && !schema.starts_with("pg_temp_")
                    }) =>
            {
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break(()),
        }
    }
}

fn drops_target(statement: &Statement, target: &[&str]) -> bool {
    matches!(statement, Statement::Drop {
        object_type: sqlparser::ast::ObjectType::View, names, if_exists: false,
        cascade: false, restrict: false, purge: false, temporary: false, table: None,
    } if matches!(names.as_slice(), [name]
         if super::compiler::ast_name(name, target)))
}

/// Render the exact SQLite statements for a replacement under a driver-owned write transaction.
/// The driver must independently compile against the still-locked native definition before use.
pub fn compile_alter(
    change: &Change,
    syntax: &Syntax,
    native_definition: &str,
) -> Result<Compiled> {
    let unsupported = crate::schema::unsupported;
    let Action::AlterView { query } = change.action() else {
        return Err(unsupported());
    };
    if syntax.grammar != Grammar::Sqlite || !syntax.transactional {
        return Err(unsupported());
    }
    let namespace = super::compiler::namespace(change, syntax.grammar)?;
    let dialect = SQLiteDialect {};
    let native = Parser::parse_sql(&dialect, native_definition).map_err(|_| unsupported())?;
    let [Statement::CreateView(view)] = native.as_slice() else {
        return Err(unsupported());
    };
    let parts = view
        .name
        .0
        .iter()
        .map(|part| part.as_ident().map(|ident| ident.value.as_str()))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(unsupported)?;
    let same_view = match parts.as_slice() {
        [name] => name.eq_ignore_ascii_case(&change.table),
        [database, name] => {
            database.eq_ignore_ascii_case(&change.database)
                && name.eq_ignore_ascii_case(&change.table)
        }
        _ => false,
    };
    if !same_view
        || view.or_alter
        || view.or_replace
        || view.materialized
        || view.secure
        || view.temporary
        || view.copy_grants
        || view.to.is_some()
        || view.params.is_some()
        || view.options != CreateTableOptions::None
        || !view.cluster_by.is_empty()
        || view.comment.is_some()
        || view.with_no_schema_binding
        || view.columns.iter().any(|column| {
            column.data_type.is_some()
                || column.options.is_some()
                || column.name.value.chars().any(char::is_control)
        })
    {
        return Err(unsupported());
    }
    let body = query_body(query);
    let validated = checked_query(body, &dialect, false)?;
    let target = format!(
        "{}.{}",
        (syntax.quote)(&change.database),
        (syntax.quote)(&change.table)
    );
    let mut header = format!("DROP VIEW {target};\nCREATE VIEW {target}");
    if !view.columns.is_empty() {
        let columns = view
            .columns
            .iter()
            .map(|column| (syntax.quote)(&column.name.value))
            .collect::<Vec<_>>()
            .join(", ");
        header.push_str(" (");
        header.push_str(&columns);
        header.push(')');
    }
    header.push_str(" AS");
    let sql = format!("{header}\n{body}");
    if sql.len() > 16 * 1024 {
        return Err(invalid());
    }
    let parsed = Parser::parse_sql(&dialect, &sql).map_err(|_| invalid())?;
    if !matches!(parsed.as_slice(), [drop, Statement::CreateView(replacement)]
        if drops_target(drop, &[namespace, &change.table])
            && super::compiler::ast_name(&replacement.name, &[&change.database, &change.table])
            && replacement.columns.len() == view.columns.len()
            && replacement.columns.iter().zip(&view.columns).all(|(new, old)| new.name.value == old.name.value)
            && replacement.query == validated)
    {
        return Err(invalid());
    }
    Ok(Compiled {
        sql,
        redacted_sql: format!("{header} …"),
    })
}

/// Compile from the resolved, previously observed view structure. The driver
/// must independently recalculate the SQL from its predispatch native snapshot.
pub fn compile_snapshot_alter(
    change: &Change,
    syntax: &Syntax,
    snapshot: &Snapshot,
) -> Result<Compiled> {
    if !snapshot.exists
        || snapshot.target.kind != SchemaKind::View
        || !change.matches_target(&snapshot.target)
    {
        return Err(unsupported());
    }
    let native_definition = snapshot
        .native_definition
        .as_deref()
        .ok_or_else(unsupported)?;
    match syntax.grammar {
        Grammar::Sqlite => compile_alter(change, syntax, native_definition),
        Grammar::MySql => {
            let columns: Vec<_> = snapshot
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect();
            compile_mariadb_alter(change, syntax, native_definition, &columns)
        }
        Grammar::PostgreSql => {
            compile_postgresql_alter(change, syntax, snapshot, native_definition)
        }
    }
}

fn compile_postgresql_alter(
    change: &Change,
    syntax: &Syntax,
    snapshot: &Snapshot,
    native_definition: &str,
) -> Result<Compiled> {
    let Action::AlterView { query } = change.action() else {
        return Err(unsupported());
    };
    let namespace = super::compiler::namespace(change, syntax.grammar)?;
    let name = [namespace, &change.table];
    let parsed =
        Parser::parse_sql(syntax.grammar.parser(), native_definition).map_err(|_| unsupported())?;
    let [Statement::CreateView(view)] = parsed.as_slice() else {
        return Err(unsupported());
    };
    if !ordinary_view_shape(view)
        || view.params.is_some()
        || !super::compiler::ast_name(&view.name, &name)
    {
        return Err(unsupported());
    }
    let native_invoker = postgresql_invoker(&view.options).map_err(|()| unsupported())?;
    // A reconstructed definition may omit reloptions. The driver must have
    // independently checked the live options, including the security mode.
    let invoker = match snapshot.options.get("security_type").map(String::as_str) {
        Some("INVOKER") if native_invoker != Some(false) => Some(true),
        Some("DEFINER") if native_invoker != Some(true) => native_invoker,
        _ => return Err(unsupported()),
    };

    // Native replacement preserves the view identity and validates the existing
    // column contract. The session must confirm that its native options and
    // dependencies allow this operation before dispatch.
    let target = format!(
        "{}.{}",
        (syntax.quote)(namespace),
        (syntax.quote)(&change.table)
    );
    compile_definition(
        query,
        syntax.grammar,
        "CREATE OR REPLACE VIEW",
        &target,
        &name,
        true,
        invoker,
    )
}

fn postgresql_invoker(options: &CreateTableOptions) -> std::result::Result<Option<bool>, ()> {
    match options {
        CreateTableOptions::None => Ok(None),
        CreateTableOptions::With(options) => match options.as_slice() {
            [
                SqlOption::KeyValue {
                    key,
                    value: Expr::Value(value),
                },
            ] if matches!(key.0.as_slice(), [part]
                    if part.as_ident().is_some_and(|ident| ident.value == "security_invoker")) =>
            {
                match value.value {
                    Value::Boolean(invoker) => Ok(Some(invoker)),
                    _ => Err(()),
                }
            }
            _ => Err(()),
        },
        _ => Err(()),
    }
}

/// Compile exactly one native MariaDB ALTER, preserving the observed security,
/// algorithm, check option, and names of the published columns.
pub fn compile_mariadb_alter(
    change: &Change,
    syntax: &Syntax,
    native_definition: &str,
    published_columns: &[&str],
) -> Result<Compiled> {
    let Action::AlterView { query } = change.action() else {
        return Err(unsupported());
    };
    if syntax.grammar != Grammar::MySql
        || change.schema().is_some()
        || syntax.transactional
        || [
            "information_schema",
            "mysql",
            "performance_schema",
            "sys",
            "sqarvo_guard",
        ]
        .iter()
        .any(|name| change.database.eq_ignore_ascii_case(name))
        || published_columns.is_empty()
        || published_columns.len() > MAX_GROUP_ITEMS
        || [change.database.as_str(), change.table.as_str()]
            .into_iter()
            .chain(published_columns.iter().copied())
            .any(|name| name.is_empty() || !maria_identifier(name))
    {
        return Err(unsupported());
    }

    let (params, check_option) = mariadb_native_options(change, native_definition)?;
    let body = query_body(query);
    let validated = checked_query(body, &MySqlDialect {}, true)?;
    if params.algorithm == Some(CreateViewAlgorithm::Merge) {
        mariadb_merge_source(body, &change.database)?;
    }
    let columns = published_columns
        .iter()
        .map(|column| (syntax.quote)(column))
        .collect::<Vec<_>>()
        .join(", ");
    let target = format!(
        "{}.{}",
        (syntax.quote)(&change.database),
        (syntax.quote)(&change.table),
    );
    let header = format!("{params}VIEW {target} ({columns}) AS");
    let sql = format!("ALTER {header}\n{body}{check_option}");
    if sql.len() > view_preview::MAX_SQL_BYTES {
        return Err(invalid());
    }

    // sqlparser accepts the equivalent CREATE header but omits MariaDB's
    // ALTER modifiers and CHECK OPTION grammar. Both emitted boundary tokens
    // are fixed, and the query cannot contain a comment or statement separator.
    let check = format!("CREATE {header}\n{body}");
    let parsed = Parser::parse_sql(&MySqlDialect {}, &check).map_err(|_| invalid())?;
    if !matches!(parsed.as_slice(), [Statement::CreateView(replacement)]
        if maria_view_shape(replacement)
            && super::compiler::ast_name(&replacement.name, &[&change.database, &change.table])
            && replacement.params.as_ref() == Some(&params)
            && replacement.columns.iter().map(|column| column.name.value.as_str())
                .eq(published_columns.iter().copied())
            && replacement.query == validated)
    {
        return Err(invalid());
    }
    Ok(Compiled {
        sql,
        redacted_sql: format!("ALTER VIEW {target} …{check_option}"),
    })
}

fn maria_identifier(value: &str) -> bool {
    value.len() <= 256 && !value.chars().any(char::is_control) && !value.contains('\\')
}

fn maria_view_shape(view: &CreateView) -> bool {
    ordinary_view_shape(view) && view.options == CreateTableOptions::None
}

fn ordinary_view_shape(view: &CreateView) -> bool {
    !view.or_alter
        && !view.or_replace
        && !view.materialized
        && !view.temporary
        && !view.secure
        && !view.if_not_exists
        && !view.copy_grants
        && !view.with_no_schema_binding
        && view.to.is_none()
        && view.cluster_by.is_empty()
        && view.comment.is_none()
        && view
            .columns
            .iter()
            .all(|column| column.options.is_none() && column.data_type.is_none())
}

fn mariadb_native_options<'a>(
    change: &Change,
    definition: &'a str,
) -> Result<(CreateViewParams, &'a str)> {
    if definition.len() > 64 * 1024 {
        return Err(unsupported());
    }
    let (create, check) = split_mariadb_check_option(query_body(definition));
    let parsed = Parser::parse_sql(&MySqlDialect {}, create).map_err(|_| unsupported())?;
    let [Statement::CreateView(view)] = parsed.as_slice() else {
        return Err(unsupported());
    };
    // SHOW CREATE normally omits the catalog, and quotes its identifiers.
    let same_target = super::compiler::ast_name(&view.name, &[&change.table])
        || super::compiler::ast_name(&view.name, &[&change.database, &change.table]);
    let Some(params) = &view.params else {
        return Err(unsupported());
    };
    if !same_target
        || !maria_view_shape(view)
        || params.algorithm.is_none()
        || params.security.is_none()
        || !matches!(&params.definer, Some(GranteeName::UserHost { user, host })
            if [user, host].into_iter().all(|ident| ident.quote_style == Some('`') && maria_identifier(&ident.value)))
    {
        return Err(unsupported());
    }
    Ok((params.clone(), check))
}

fn split_mariadb_check_option(definition: &str) -> (&str, &str) {
    [
        " WITH CASCADED CHECK OPTION",
        " WITH LOCAL CHECK OPTION",
        " WITH CHECK OPTION",
    ]
    .into_iter()
    .find_map(|modifier| {
        definition
            .strip_suffix(modifier)
            .map(|query| (query, modifier))
    })
    .unwrap_or((definition, ""))
}

/// The single local relation that a MariaDB MERGE definition requires.
/// The driver must still prove that it names a suitable native base table.
pub fn mariadb_merge_source(body: &str, catalog: &str) -> Result<Source> {
    let query = checked_query(query_body(body), &MySqlDialect {}, true)?;
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(unsupported());
    };
    let [source] = select.from.as_slice() else {
        return Err(unsupported());
    };
    if query.with.is_some()
        || query.limit_clause.is_some()
        || select.distinct.is_some()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || !matches!(&select.group_by, GroupByExpr::Expressions(expressions, modifiers)
            if expressions.is_empty() && modifiers.is_empty())
        || !matches!(source.relation, TableFactor::Table { .. })
        || !source.joins.is_empty()
        || select.visit(&mut NoSubqueries).is_break()
    {
        return Err(unsupported());
    }

    // Reuse the read-only SQL validator for all remaining syntax, including
    // refusing routine calls with unverified MariaDB resolution.
    let vetted =
        view_preview::check_sql(body, catalog, Flavor::MariaDb).map_err(|_| unsupported())?;
    let [source] = <[Source; 1]>::try_from(vetted.sources).map_err(|_| unsupported())?;
    Ok(source)
}

struct NoSubqueries;

impl Visitor for NoSubqueries {
    type Break = ();

    fn pre_visit_query(&mut self, _query: &Query) -> ControlFlow<()> {
        ControlFlow::Break(())
    }
}

/// The exact SELECT text within a native view definition. The full DDL is
/// retained separately, including attributes that cannot be edited.
pub fn native_query(definition: &str, dialect: &dyn Dialect) -> Option<String> {
    // MariaDB appends CHECK OPTION to the native DDL. The parser in use does
    // not accept this modifier, and the original text is retained elsewhere.
    let definition = query_body(definition);
    let definition = if dialect.is::<MySqlDialect>() {
        split_mariadb_check_option(definition).0
    } else {
        definition
    };
    let parsed = Parser::parse_sql(dialect, definition).ok()?;
    let [Statement::CreateView(view)] = parsed.as_slice() else {
        return None;
    };
    if view.materialized || !select_expression(&view.query.body) {
        return None;
    }
    let tokens = Tokenizer::new(dialect, definition)
        .tokenize_with_location()
        .ok()?;
    let as_index = tokens.iter().position(|token| {
        matches!(&token.token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("AS"))
    })?;
    let location = tokens[as_index + 1..]
        .iter()
        .find(|token| !matches!(token.token, Token::Whitespace(_)))?
        .span
        .start;
    let line = usize::try_from(location.line.checked_sub(1)?).ok()?;
    let column = usize::try_from(location.column.checked_sub(1)?).ok()?;
    let prefix = definition
        .split_inclusive('\n')
        .take(line)
        .map(str::len)
        .sum::<usize>();
    let char_offset = definition.get(prefix..)?.char_indices().nth(column)?.0;
    let body = query_body(definition.get(prefix + char_offset..)?);
    let sql = Parser::parse_sql(dialect, body).ok()?;
    matches!(sql.as_slice(), [Statement::Query(query)] if *query == view.query)
        .then(|| body.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syntax() -> Syntax {
        Syntax {
            quote: |name| format!("`{}`", name.replace('`', "``")),
            grammar: Grammar::MySql,
            transactional: false,
            table_suffix: "",
            inline_identity: false,
            column_type: |_| String::new(),
            identity: |_| None,
        }
    }

    fn alter(body: &str) -> Change {
        Change {
            database: "app".into(),
            table: "active".into(),
            action: Action::AlterView { query: body.into() },
        }
    }

    const NATIVE_MERGE: &str = "CREATE ALGORITHM=MERGE DEFINER=`old``owner`@`127.0.0.%` SQL SECURITY DEFINER VIEW `active` AS select `app`.`users`.`id` AS `id` from `users` where `app`.`users`.`id` < 3 WITH LOCAL CHECK OPTION";

    #[test]
    fn mariadb_alter_keeps_quoted_principal_check_and_published_columns() {
        let query = "SELECT id, label FROM app.users WHERE id < 4;";
        let compiled = compile_mariadb_alter(
            &alter(query),
            &syntax(),
            NATIVE_MERGE,
            &["id", "label`value"],
        )
        .unwrap();
        assert_eq!(
            compiled.sql,
            "ALTER ALGORITHM = MERGE DEFINER = `old``owner`@`127.0.0.%` SQL SECURITY DEFINER VIEW `app`.`active` (`id`, `label``value`) AS\nSELECT id, label FROM app.users WHERE id < 4 WITH LOCAL CHECK OPTION",
        );
        assert!(!compiled.redacted_sql.contains("old"));
        let source = mariadb_merge_source(query, "app").unwrap();
        assert_eq!(source.name, "users");
        assert_eq!(
            native_query(NATIVE_MERGE, &MySqlDialect {}).as_deref(),
            Some("select `app`.`users`.`id` AS `id` from `users` where `app`.`users`.`id` < 3"),
        );
    }

    #[test]
    fn mariadb_alter_keeps_undefined_or_temptable_algorithm() {
        for algorithm in ["UNDEFINED", "TEMPTABLE"] {
            let native = format!(
                "CREATE ALGORITHM={algorithm} DEFINER=`u`@`%` SQL SECURITY INVOKER VIEW `app`.`active` AS select 7 AS `id`"
            );
            let sql = compile_mariadb_alter(
                &alter("SELECT COUNT(*) FROM app.users"),
                &syntax(),
                &native,
                &["id"],
            )
            .unwrap()
            .sql;
            assert!(sql.starts_with(&format!("ALTER ALGORITHM = {algorithm} ")));
            assert!(sql.ends_with("SELECT COUNT(*) FROM app.users"));
        }
    }

    #[test]
    fn mariadb_alter_declines_unverified_native_attributes_and_draft_tokens() {
        for native in [
            NATIVE_MERGE.replace("`active`", "`other`"),
            NATIVE_MERGE.replace("DEFINER=`old``owner`@`127.0.0.%` ", ""),
            NATIVE_MERGE.replace("`old``owner`@`127.0.0.%`", "CURRENT_USER"),
            NATIVE_MERGE.replace("`old``owner`@`127.0.0.%`", "`role`"),
            NATIVE_MERGE.replace("WITH LOCAL CHECK OPTION", "WITH FOREIGN CHECK OPTION"),
        ] {
            assert!(
                compile_mariadb_alter(&alter("SELECT id FROM users"), &syntax(), &native, &["id"],)
                    .is_err(),
                "{native}"
            );
        }
        for query in [
            "SELECT id FROM users; DROP VIEW active",
            "SELECT id FROM users -- ignored check",
            "SELECT id FROM users # ignored check",
            "SELECT id FROM users /*!50001 LIMIT 1 */",
            "SELECT @user FROM users",
        ] {
            assert!(
                compile_mariadb_alter(&alter(query), &syntax(), NATIVE_MERGE, &["id"]).is_err(),
                "{query}"
            );
        }
    }

    #[test]
    fn mariadb_merge_rejects_queries_that_could_silently_downgrade() {
        for query in [
            "SELECT DISTINCT id FROM users",
            "SELECT COUNT(id) FROM users",
            "SELECT ROW_NUMBER() OVER (ORDER BY id) FROM users",
            "SELECT id FROM users GROUP BY id",
            "SELECT id FROM users HAVING id > 2",
            "SELECT id FROM users LIMIT 1",
            "SELECT id FROM users UNION SELECT id FROM users",
            "SELECT id FROM users WHERE EXISTS(SELECT id FROM users)",
            "SELECT id FROM (SELECT id FROM users) AS src",
            "SELECT id FROM external.users",
            "SELECT u.id FROM users u JOIN users peer ON u.id = peer.id",
            "SELECT id FROM users WHERE stored_routine(id) = 4",
            "SELECT id FROM users FOR SHARE",
        ] {
            assert!(mariadb_merge_source(query, "app").is_err(), "{query}");
        }
        let source = mariadb_merge_source(
            "SELECT u.id + 1 FROM app.users AS u WHERE u.id > 0 ORDER BY u.id",
            "app",
        )
        .unwrap();
        assert_eq!(source.name, "users");
        assert_eq!(source.alias.as_deref(), Some("u"));
    }
}
