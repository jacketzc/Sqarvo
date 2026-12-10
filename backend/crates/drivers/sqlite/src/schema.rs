//! Structure reads and guarded DDL on the SQLite connection actor.

mod creation;
pub(crate) mod preview;
mod views;

use std::collections::BTreeMap;

use rusqlite::{Connection, Params, Row};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result, SessionId};
use sqarvo_driver_api::ddl::compiler::{Effect, check_inspection, compile};
use sqarvo_driver_api::ddl::{Action, Change, Inspection};
use sqarvo_driver_api::schema::{
    ACTIONS, Atomicity, Availability, ConcurrencyProtection, DefaultValue, Dependency, Execution,
    ExecutionPolicy, IndexPart, MAX_GROUP_ITEMS, MAX_SNAPSHOT_BYTES, Outcome, RecoveryMarker,
    SchemaColumn, SchemaConstraint, SchemaIndex, SchemaKind, SchemaTarget, Snapshot, Step,
    StepResult, StepState, stale, unsupported,
};
use sqlparser::ast::{ColumnOption, CreateTable, Expr, Statement, UnaryOperator, Value};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use crate::error::map_sqlite_error;
use crate::metadata::{
    MAIN_DATABASE, canonical_database, master_table, native_expression, sqlite_checks,
};

const MAX_STEPS: usize = 8;
const MAX_PLAN_SQL: usize = 128 * 1024;
const MAX_BUSY_MILLIS: i64 = 5000;
pub(crate) use creation::CreationWitness;
pub(super) const EXECUTION_POLICY: ExecutionPolicy = ExecutionPolicy {
    atomicity: Atomicity::Transactional,
    protection: ConcurrencyProtection::Transaction,
};

pub(crate) fn read(
    connection: &Connection,
    target: SchemaTarget,
    uses_file_uri: bool,
    creation: &mut Option<CreationWitness>,
) -> Result<Snapshot> {
    read_transaction(connection, || {
        let mut snapshot = snapshot(connection, target, uses_file_uri)?;
        CreationWitness::corroborate(creation, connection, &mut snapshot);
        Ok(snapshot)
    })
}

pub(crate) fn inspect(
    connection: &Connection,
    change: &Change,
    uses_file_uri: bool,
) -> Result<Inspection> {
    read_transaction(connection, || {
        check_write_context(connection, uses_file_uri)?;
        inspect_locked(connection, change)
    })
}

fn read_transaction<T>(connection: &Connection, read: impl FnOnce() -> Result<T>) -> Result<T> {
    if !connection.is_autocommit() {
        return Err(active_transaction());
    }
    if pragma_flag(connection, "read_uncommitted")? || !bounded_busy_timeout(connection)? {
        return Err(unsafe_session_setting());
    }
    connection
        .execute_batch("BEGIN DEFERRED")
        .map_err(db_error)?;
    let result = read();
    connection.execute_batch("ROLLBACK").map_err(db_error)?;
    result
}

fn snapshot(
    connection: &Connection,
    mut target: SchemaTarget,
    uses_file_uri: bool,
) -> Result<Snapshot> {
    if rusqlite::version_number() < 3_037_000 || target.schema.is_some() {
        return Err(unsupported());
    }
    if target.catalog.is_empty() || target.name.is_empty() || target.name.contains('\0') {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Schema snapshots require an explicit SQLite catalog and object name",
        ));
    }
    target.catalog = canonical_database(connection, &target.catalog)?;
    let master = master_table(&target.catalog);
    let mut budget = TextBudget(MAX_SNAPSHOT_BYTES);
    let mut definitions = bounded(
        connection,
        &format!(
            "SELECT name, type, sql, rootpage FROM {master}
             WHERE name = ? COLLATE NOCASE AND type IN ('table', 'view')"
        ),
        [&target.name],
        |row| {
            Ok((
                budget.text(row, 0)?,
                budget.text(row, 1)?,
                budget.optional_text(row, 2)?,
                row.get::<_, i64>(3).map_err(db_error)?,
            ))
        },
    )?;
    let Some((name, kind, definition, root_page)) = definitions.pop() else {
        let mut result = Snapshot::new(target, false);
        result
            .coverage
            .insert("existence".into(), Availability::Available);
        stamp_snapshot(connection, &mut result, uses_file_uri)?;
        result.check_budget()?;
        return Ok(result);
    };
    if kind
        != match target.kind {
            SchemaKind::Table => "table",
            SchemaKind::View => "view",
        }
    {
        return Err(Error::failed_precondition(
            ErrorCode::SCHEMA_BLOCKED,
            "An object of a different kind uses this SQLite name",
        ));
    }
    if name.to_ascii_lowercase().starts_with("sqlite_") {
        return Err(unsupported());
    }
    target.name = name;
    let mut result = Snapshot::new(target, true);
    result.native_definition = definition;
    if result.native_definition.is_none() {
        return Err(unsupported());
    }
    result
        .coverage
        .insert("native_definition".into(), Availability::Available);
    read_structure(connection, &mut result, &master, &mut budget)?;
    read_dependencies(connection, &mut result, &master, &mut budget)?;
    stamp_snapshot(connection, &mut result, uses_file_uri)?;
    if root_page > 0
        && result.target.catalog == MAIN_DATABASE
        && result
            .options
            .get("sqlite.object_type")
            .is_some_and(|kind| kind == "table")
        && let Ok(scope) = file_scope(connection)
    {
        result.object_identity = Some(sqarvo_driver_api::schema::hash(
            format!("sqlite-table-v1:{scope}:{root_page}").as_bytes(),
        ));
    }
    result.check_budget()?;
    Ok(result)
}

fn read_structure(
    connection: &Connection,
    result: &mut Snapshot,
    master: &str,
    budget: &mut TextBudget,
) -> Result<()> {
    let (table_type, without_rowid, strict): (String, bool, bool) = connection
        .query_row(
            "SELECT type, wr, strict FROM pragma_table_list WHERE schema = ? AND name = ?",
            [&result.target.catalog, &result.target.name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(db_error)?;
    if table_type == "shadow" {
        return Err(unsupported());
    }
    result
        .options
        .insert("sqlite.object_type".into(), table_type.clone());
    if result.target.kind == SchemaKind::Table {
        result
            .options
            .insert("sqlite.without_rowid".into(), without_rowid.to_string());
        result
            .options
            .insert("sqlite.strict".into(), strict.to_string());
        result.indexes = indexes(connection, &result.target, master, budget)?;
        result.coverage.insert(
            "index_expressions".into(),
            index_expression_coverage(&result.indexes),
        );
    }
    let native = result
        .native_definition
        .as_deref()
        .and_then(parse_table_definition);
    read_columns(
        connection,
        result,
        &table_type,
        without_rowid,
        native.as_ref(),
        budget,
    )?;
    if table_type == "table" {
        result.constraints = constraints(connection, result, native.as_ref(), budget)?;
        result
            .coverage
            .insert("primary_key".into(), Availability::Available);
        result.coverage.insert(
            "constraints".into(),
            if native.is_some() {
                Availability::Available
            } else {
                Availability::Unknown
            },
        );
    }
    Ok(())
}

// Native column attributes, generated expressions, and key order are projected in one pass.
#[allow(clippy::too_many_lines)]
fn read_columns(
    connection: &Connection,
    result: &mut Snapshot,
    table_type: &str,
    without_rowid: bool,
    definition: Option<&CreateTable>,
    budget: &mut TextBudget,
) -> Result<()> {
    let catalog = result.target.catalog.as_str();
    let table = result.target.name.as_str();
    let columns = column_entries(connection, catalog, table, budget);
    let columns = match columns {
        Err(error) if result.target.kind == SchemaKind::View && error.code() == ErrorCode::IO => {
            // A view with an unresolved source still has a valid native definition.
            result
                .coverage
                .insert("columns".into(), Availability::Unknown);
            return Ok(());
        }
        other => other?,
    };
    result
        .coverage
        .insert("columns".into(), Availability::Available);
    let ordinary_table = table_type == "table";
    let key_has_index = result.indexes.iter().any(|index| {
        index
            .properties
            .get("sqlite.origin")
            .is_some_and(|origin| origin == "pk")
    });
    let single_primary = columns.iter().filter(|(_, order, _)| *order != 0).count() == 1;
    let mut primary = Vec::new();
    let mut generated_expressions_known = true;
    let mut collation_known = true;
    for (mut column, key_order, hidden) in columns {
        if key_order != 0 {
            primary.push((key_order, column.name.clone()));
        }
        let generated = match hidden {
            0 => "none",
            1 => "hidden",
            2 => "virtual",
            3 => "stored",
            _ => "unknown",
        };
        column
            .properties
            .insert("sqlite.column_kind".into(), generated.into());
        let attributes_known =
            ordinary_table && read_column_attributes(connection, catalog, table, &mut column);
        column.properties.insert(
            "design_locked".into(),
            (!attributes_known || hidden != 0).to_string(),
        );
        if ordinary_table {
            collation_known &= attributes_known;
            let rowid_alias = !without_rowid
                && !key_has_index
                && single_primary
                && key_order == 1
                && column.declared_type.eq_ignore_ascii_case("integer");
            if rowid_alias {
                column.nullable = Some(false);
            }
            for property in ["sqlite.rowid_alias", "identity_alias"] {
                column
                    .properties
                    .insert(property.into(), rowid_alias.to_string());
            }
            if matches!(hidden, 2 | 3) {
                let native = result
                    .native_definition
                    .as_deref()
                    .and_then(|sql| generation_expression(sql, definition?, &column.name));
                if let Some(expression) = native {
                    column
                        .properties
                        .insert("generation_expression".into(), expression);
                } else {
                    generated_expressions_known = false;
                }
            }
        } else {
            column.nullable = None;
            column.default = DefaultValue::Unknown;
        }
        result.columns.push(column);
    }
    primary.sort_unstable_by_key(|(order, _)| *order);
    result.primary_key = primary.into_iter().map(|(_, name)| name).collect();
    result.coverage.insert(
        "column_collations".into(),
        if ordinary_table && collation_known {
            Availability::Available
        } else {
            Availability::Unknown
        },
    );
    result.coverage.insert(
        "generation_expressions".into(),
        if ordinary_table && generated_expressions_known {
            Availability::Available
        } else {
            Availability::Unknown
        },
    );
    Ok(())
}

fn read_column_attributes(
    connection: &Connection,
    catalog: &str,
    table: &str,
    column: &mut SchemaColumn,
) -> bool {
    let Ok((_, collation, _, _, autoincrement)) =
        connection.column_metadata(Some(catalog), table, column.name.as_str())
    else {
        return false;
    };
    column
        .properties
        .insert("sqlite.autoincrement".into(), autoincrement.to_string());
    column
        .properties
        .insert("identity".into(), autoincrement.to_string());
    let Some(name) = collation.and_then(|name| name.to_str().ok()) else {
        return false;
    };
    column
        .properties
        .insert("collation".into(), name.to_owned());
    true
}

fn column_entries(
    connection: &Connection,
    catalog: &str,
    table: &str,
    budget: &mut TextBudget,
) -> Result<Vec<(SchemaColumn, u32, u32)>> {
    bounded(
        connection,
        "SELECT name, type, \"notnull\", dflt_value, pk, hidden
         FROM pragma_table_xinfo(?1, ?2) ORDER BY cid",
        [table, catalog],
        |row| {
            Ok((
                SchemaColumn {
                    name: budget.text(row, 0)?,
                    declared_type: budget.text(row, 1)?,
                    nullable: Some(!row.get::<_, bool>(2).map_err(db_error)?),
                    default: default_value(budget.optional_text(row, 3)?),
                    properties: BTreeMap::new(),
                },
                row.get::<_, u32>(4).map_err(db_error)?,
                row.get::<_, u32>(5).map_err(db_error)?,
            ))
        },
    )
}

fn parse_table_definition(sql: &str) -> Option<CreateTable> {
    // The native SQL remains in the snapshot even when parsing is unsupported.
    match parse_definition(sql)? {
        Statement::CreateTable(table) => Some(table),
        _ => None,
    }
}

fn parse_definition(sql: &str) -> Option<Statement> {
    if sql.len() > 256 * 1024 {
        return None;
    }
    let mut statements = Parser::parse_sql(&SQLiteDialect {}, sql).ok()?;
    (statements.len() == 1).then(|| statements.pop()).flatten()
}

fn generation_expression(sql: &str, definition: &CreateTable, name: &str) -> Option<String> {
    definition
        .columns
        .iter()
        .find(|column| column.name.value == name)?
        .options
        .iter()
        .find_map(|option| {
            if let ColumnOption::Generated {
                generation_expr: Some(expression),
                ..
            } = &option.option
            {
                native_expression(sql, expression)
            } else {
                None
            }
        })
}

fn default_value(raw: Option<String>) -> DefaultValue {
    let Some(raw) = raw else {
        return DefaultValue::Absent;
    };
    let parsed = Parser::new(&SQLiteDialect {})
        .try_with_sql(&raw)
        .ok()
        .and_then(|mut parser| {
            let expression = parser.parse_expr().ok()?;
            (parser.peek_token().token == Token::EOF).then_some(expression)
        });
    match parsed.as_ref().map(ungroup) {
        Some(Expr::Value(value)) if value.value == Value::Null => DefaultValue::Null,
        Some(Expr::Value(_)) => DefaultValue::Constant(raw),
        Some(Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            expr,
        }) if matches!(ungroup(expr), Expr::Value(value) if matches!(value.value, Value::Number(..))) => {
            DefaultValue::Constant(raw)
        }
        // SQLite permits double-quoted string defaults. Retain the spelling
        // when the parser sees an identifier instead of predicting evaluation.
        Some(Expr::Identifier(_))
            if !matches!(
                raw.to_ascii_uppercase().as_str(),
                "CURRENT_DATE" | "CURRENT_TIME" | "CURRENT_TIMESTAMP"
            ) =>
        {
            DefaultValue::Native(raw)
        }
        Some(_) => DefaultValue::Expression(raw),
        None => DefaultValue::Native(raw),
    }
}

fn ungroup(mut expression: &Expr) -> &Expr {
    while let Expr::Nested(next) = expression {
        expression = next;
    }
    expression
}

fn index_expression_coverage(indexes: &[SchemaIndex]) -> Availability {
    let complete = indexes.iter().all(|index| {
        (index.properties["sqlite.partial"] == "false"
            || index.properties.contains_key("predicate"))
            && index.parts.iter().all(|part| {
                part.properties["sqlite.part_kind"] != "expression"
                    || part.properties.contains_key("expression")
            })
    });
    if complete {
        Availability::Available
    } else {
        Availability::Unknown
    }
}

fn indexes(
    connection: &Connection,
    target: &SchemaTarget,
    master: &str,
    budget: &mut TextBudget,
) -> Result<Vec<SchemaIndex>> {
    let query = format!(
        "SELECT i.name, i.\"unique\", i.origin, i.partial, s.sql
         FROM pragma_index_list(?1, ?2) AS i
         LEFT JOIN {master} AS s ON s.name = i.name AND s.type = 'index'
         ORDER BY i.name COLLATE BINARY"
    );
    let mut indexes = bounded(connection, &query, [&target.name, &target.catalog], |row| {
        Ok(SchemaIndex {
            name: budget.text(row, 0)?,
            unique: Some(row.get(1).map_err(db_error)?),
            properties: BTreeMap::from([
                ("sqlite.origin".into(), budget.text(row, 2)?),
                (
                    "sqlite.partial".into(),
                    row.get::<_, bool>(3).map_err(db_error)?.to_string(),
                ),
            ]),
            parts: Vec::new(),
            native_definition: budget.optional_text(row, 4)?,
        })
    })?;
    let mut total_parts = 0;
    for index in &mut indexes {
        index.parts = bounded(
            connection,
            "SELECT cid, name, \"desc\", coll, key FROM pragma_index_xinfo(?1, ?2) ORDER BY seqno",
            [&index.name, &target.catalog],
            |row| {
                total_parts += 1;
                if total_parts > MAX_GROUP_ITEMS {
                    return Err(limit());
                }
                let kind = match row.get::<_, i64>(0).map_err(db_error)? {
                    -2 => "expression",
                    -1 => "rowid",
                    _ => "column",
                };
                let mut properties = BTreeMap::from([
                    ("sqlite.part_kind".into(), kind.into()),
                    (
                        "sqlite.key".into(),
                        row.get::<_, bool>(4).map_err(db_error)?.to_string(),
                    ),
                    (
                        "descending".into(),
                        row.get::<_, bool>(2).map_err(db_error)?.to_string(),
                    ),
                ]);
                if let Some(collation) = budget.optional_text(row, 3)? {
                    properties.insert("collation".into(), collation);
                }
                Ok(IndexPart {
                    column: budget.optional_text(row, 1)?,
                    properties,
                })
            },
        )?;
        let Some(ddl) = index.native_definition.as_deref() else {
            continue;
        };
        if let Some(Statement::CreateIndex(definition)) = parse_definition(ddl) {
            let keys = index
                .parts
                .iter_mut()
                .filter(|part| part.properties["sqlite.key"] == "true");
            for (native, key) in definition.columns.iter().zip(keys) {
                if key.properties["sqlite.part_kind"] == "expression"
                    && let Some(expression) = native_expression(ddl, &native.column.expr)
                {
                    key.properties.insert("expression".into(), expression);
                }
            }
            if let Some(predicate) = definition
                .predicate
                .as_ref()
                .and_then(|expr| native_expression(ddl, expr))
            {
                index.properties.insert("predicate".into(), predicate);
            }
        }
    }
    Ok(indexes)
}

fn constraints(
    connection: &Connection,
    snapshot: &Snapshot,
    parsed: Option<&CreateTable>,
    budget: &mut TextBudget,
) -> Result<Vec<SchemaConstraint>> {
    let mut result = foreign_keys(connection, &snapshot.target, budget)?;
    if !snapshot.primary_key.is_empty() {
        result.push(constraint("primary_key", snapshot.primary_key.clone()));
    }
    result.extend(snapshot.indexes.iter().filter_map(|index| {
        if index
            .properties
            .get("sqlite.origin")
            .is_some_and(|origin| origin == "u")
        {
            let columns = index
                .parts
                .iter()
                .filter(|part| {
                    part.properties
                        .get("sqlite.key")
                        .is_some_and(|key| key == "true")
                })
                .filter_map(|part| part.column.clone())
                .collect();
            Some(constraint("unique", columns))
        } else {
            None
        }
    }));
    if let Some(ddl) = snapshot.native_definition.as_deref()
        && let Some(parsed) = parsed
    {
        result.extend(sqlite_checks(ddl, parsed).into_iter().map(|check| {
            let mut constraint = constraint("check", check.columns.unwrap_or_default());
            constraint.name = check.name;
            if let Some(expression) = check.check_expression {
                constraint
                    .properties
                    .insert("expression".into(), expression);
            }
            constraint
        }));
    }
    Ok(result)
}

fn constraint(kind: &str, columns: Vec<String>) -> SchemaConstraint {
    SchemaConstraint {
        kind: kind.into(),
        name: None,
        columns,
        referenced_columns: Vec::new(),
        properties: BTreeMap::new(),
    }
}

fn foreign_keys(
    connection: &Connection,
    target: &SchemaTarget,
    budget: &mut TextBudget,
) -> Result<Vec<SchemaConstraint>> {
    let mut keys = Vec::new();
    let mut current = None;
    bounded(
        connection,
        "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete, \"match\"
         FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
        [&target.name, &target.catalog],
        |row| {
            let id = row.get::<_, i64>(0).map_err(db_error)?;
            if current != Some(id) {
                let mut fk = constraint("foreign_key", Vec::new());
                fk.properties = BTreeMap::from([
                    ("referenced_catalog".into(), target.catalog.clone()),
                    ("referenced_table".into(), budget.text(row, 1)?),
                    ("on_update".into(), budget.text(row, 4)?),
                    ("on_delete".into(), budget.text(row, 5)?),
                    ("sqlite.effective_match".into(), budget.text(row, 6)?),
                ]);
                keys.push(fk);
                current = Some(id);
            }
            if let Some(fk) = keys.last_mut() {
                fk.columns.push(budget.text(row, 2)?);
                fk.referenced_columns.push(budget.optional_text(row, 3)?);
            }
            Ok(())
        },
    )?;
    Ok(keys)
}

fn read_dependencies(
    connection: &Connection,
    snapshot: &mut Snapshot,
    master: &str,
    budget: &mut TextBudget,
) -> Result<()> {
    let target = &snapshot.target;
    let triggers = format!(
        "SELECT 'trigger', name, sql FROM {master}
         WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE ORDER BY name COLLATE BINARY",
    );
    let mut read_dependency = |row: &Row<'_>| {
        Ok(Dependency {
            kind: budget.text(row, 0)?,
            name: budget.text(row, 1)?,
            native_definition: budget.optional_text(row, 2)?,
        })
    };
    snapshot.dependencies = bounded(connection, &triggers, [&target.name], &mut read_dependency)?;
    let bounded_catalog: bool = connection
        .query_row(
            &format!("SELECT count(*) <= 2048 FROM (SELECT 1 FROM {master} LIMIT 2049)"),
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if bounded_catalog && target.kind == SchemaKind::Table {
        let inbound = format!(
            "SELECT 'referencing_table', s.name, s.sql FROM {master} AS s
             WHERE s.type = 'table' AND s.name <> ?1 COLLATE NOCASE
               AND EXISTS (SELECT 1 FROM pragma_foreign_key_list(s.name, ?2) AS fk
                           WHERE fk.\"table\" = ?1 COLLATE NOCASE)
             ORDER BY s.name COLLATE BINARY"
        );
        snapshot.dependencies.extend(bounded(
            connection,
            &inbound,
            [&target.name, &target.catalog],
            read_dependency,
        )?);
    }
    let opaque_bodies: bool = connection
        .query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {master} WHERE type IN ('view', 'trigger'))
                 OR EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE type IN ('view', 'trigger'))"
            ),
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    snapshot.coverage.insert(
        "dependencies".into(),
        if bounded_catalog && !opaque_bodies {
            Availability::Available
        } else {
            Availability::Unknown
        },
    );
    Ok(())
}

fn stamp_snapshot(
    connection: &Connection,
    snapshot: &mut Snapshot,
    uses_file_uri: bool,
) -> Result<()> {
    let sequence: i32 = connection
        .pragma_query_value(Some(&snapshot.target.catalog), "schema_version", |row| {
            row.get(0)
        })
        .map_err(db_error)?;
    snapshot.concurrency = Some(sequence.to_string());
    snapshot.catalog_sequence = Some(u32::from_ne_bytes(sequence.to_ne_bytes()));
    if snapshot.target.kind == SchemaKind::View {
        snapshot
            .actions
            .extend(ACTIONS.map(|action| (action.into(), Availability::Unsupported)));
        views::stamp(connection, snapshot, uses_file_uri);
        return Ok(());
    }
    let write = write_availability(connection, snapshot, uses_file_uri);
    for action in ACTIONS {
        let applicable = snapshot.target.kind == SchemaKind::Table
            && if snapshot.exists {
                action != "create_table"
            } else {
                action == "create_table"
            };
        snapshot.actions.insert(
            action.into(),
            if applicable {
                write
            } else {
                Availability::Unsupported
            },
        );
    }
    if snapshot.exists && snapshot.target.kind == SchemaKind::Table {
        let editable = snapshot
            .options
            .get("sqlite.object_type")
            .is_some_and(|kind| kind == "table")
            && snapshot
                .options
                .get("sqlite.strict")
                .is_some_and(|strict| strict == "false");
        snapshot.coverage.insert(
            "field_editing".into(),
            if editable {
                Availability::Available
            } else {
                Availability::Unsupported
            },
        );

        snapshot
            .coverage
            .insert("indexes".into(), Availability::Available);
        snapshot
            .coverage
            .insert("options".into(), Availability::Available);
        snapshot
            .coverage
            .insert("character_set".into(), Availability::Unsupported);
        // Constraint names, declarations and expressions that cannot be projected
        // from native pragmas remain in the complete native definition.
        snapshot
            .coverage
            .insert("constraint_declarations".into(), Availability::Unknown);
    }
    Ok(())
}

fn write_availability(
    connection: &Connection,
    snapshot: &Snapshot,
    uses_file_uri: bool,
) -> Availability {
    if snapshot.target.catalog != MAIN_DATABASE || snapshot.target.kind != SchemaKind::Table {
        return Availability::Unsupported;
    }
    match check_write_context(connection, uses_file_uri) {
        Ok(()) => {}
        Err(error) if error.category() == ErrorCategory::PermissionDenied => {
            return Availability::PermissionDenied;
        }
        Err(_) => return Availability::Unknown,
    }
    let change = Change {
        database: snapshot.target.catalog.clone(),
        table: snapshot.target.name.clone(),
        action: Action::DropTable { if_exists: false },
    };
    match inspect_locked(connection, &change) {
        Ok(inspection)
            if !snapshot.exists
                && !inspection.destination_exists
                && inspection.dependencies_known =>
        {
            Availability::Available
        }
        Ok(inspection)
            if snapshot.exists
                && check_inspection(&change, &inspection, &crate::ddl::syntax()).is_ok() =>
        {
            Availability::Available
        }
        _ => Availability::Unknown,
    }
}

fn inspect_locked(connection: &Connection, change: &Change) -> Result<Inspection> {
    if change.action.is_view() {
        return views::inspect(connection, change);
    }
    let mut inspection = crate::ddl::inspect(connection, change)?;
    let temp_dependencies: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE type IN ('view', 'trigger'))",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    inspection.dependencies_known &= !temp_dependencies;
    Ok(inspection)
}

fn check_write_context(connection: &Connection, uses_file_uri: bool) -> Result<()> {
    if rusqlite::version_number() < 3_037_000 || uses_file_uri {
        return Err(unsupported());
    }
    if connection.is_readonly(MAIN_DATABASE).map_err(db_error)?
        || connection
            .pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))
            .map_err(db_error)?
    {
        return Err(Error::new(
            crate::error::SQLITE_READ_ONLY,
            ErrorCategory::PermissionDenied,
            "SQLite schema changes require a writable connection",
        ));
    }
    for flag in [
        "writable_schema",
        "legacy_alter_table",
        "ignore_check_constraints",
        "read_uncommitted",
    ] {
        if pragma_flag(connection, flag)? {
            return Err(unsafe_session_setting());
        }
    }
    let journal: String = connection
        .pragma_query_value(Some(MAIN_DATABASE), "journal_mode", |row| row.get(0))
        .map_err(db_error)?;
    let durable: i64 = connection
        .pragma_query_value(Some(MAIN_DATABASE), "synchronous", |row| row.get(0))
        .map_err(db_error)?;
    let attached: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name NOT IN ('main','temp'))",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if !matches!(journal.as_str(), "wal" | "delete" | "truncate" | "persist")
        || !bounded_busy_timeout(connection)?
        || durable == 0
        || attached
    {
        return Err(unsupported());
    }
    file_scope(connection)?;
    Ok(())
}

fn pragma_flag(connection: &Connection, flag: &str) -> Result<bool> {
    connection
        .pragma_query_value(None, flag, |row| row.get(0))
        .map_err(db_error)
}

fn bounded_busy_timeout(connection: &Connection) -> Result<bool> {
    let busy = connection
        .pragma_query_value(None, "busy_timeout", |row| row.get::<_, i64>(0))
        .map_err(db_error)?;
    Ok((0..=MAX_BUSY_MILLIS).contains(&busy))
}

fn unsafe_session_setting() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_BLOCKED,
        "A SQLite session setting prevents verifying the schema change",
    )
}

#[cfg(unix)]
fn file_scope(connection: &Connection) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    use std::time::UNIX_EPOCH;

    let path = connection
        .path()
        .filter(|path| !path.is_empty())
        .ok_or_else(unsupported)?;
    let metadata = std::fs::metadata(path).map_err(|_| unsupported())?;
    let created = metadata
        .created()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .ok_or_else(unsupported)?;
    let mut moved = -1;
    connection
        .file_control(
            Some(MAIN_DATABASE),
            rusqlite::FileControl::HasMoved(&mut moved),
        )
        .map_err(|_| unsupported())?;
    // HAS_MOVED compares the opened handle's inode to the current path. A
    // second stat must still identify that same regular file after the check.
    let observed = std::fs::metadata(path).map_err(|_| unsupported())?;
    if moved != 0
        || !metadata.is_file()
        || metadata.nlink() != 1
        || observed.nlink() != 1
        || (metadata.dev(), metadata.ino()) != (observed.dev(), observed.ino())
    {
        return Err(unsupported());
    }
    let identity = format!(
        "sqlite-file-v1:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        created.as_secs(),
        created.subsec_nanos(),
    );
    Ok(sqarvo_driver_api::schema::hash(identity.as_bytes()))
}

#[cfg(not(unix))]
fn file_scope(_connection: &Connection) -> Result<String> {
    Err(unsupported())
}

pub(crate) fn recovery_marker(
    connection: &Connection,
    session_id: SessionId,
    uses_file_uri: bool,
) -> Result<RecoveryMarker> {
    if uses_file_uri || !connection.is_autocommit() {
        return Err(unsupported());
    }
    Ok(RecoveryMarker {
        scope: file_scope(connection)?,
        worker: session_id.to_string(),
    })
}

pub(crate) fn recovery_stopped(
    connection: &Connection,
    current: &RecoveryMarker,
    original: &RecoveryMarker,
    uses_file_uri: bool,
) -> Result<bool> {
    if current.scope != original.scope || current.worker == original.worker {
        return Ok(false);
    }
    check_write_context(connection, uses_file_uri)?;
    connection
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(db_error)?;
    let matched = file_scope(connection).is_ok_and(|scope| scope == original.scope);
    connection.execute_batch("ROLLBACK").map_err(db_error)?;
    Ok(matched)
}

pub(crate) fn apply(
    connection: &Connection,
    steps: &[Step],
    current: &RecoveryMarker,
    expected: &RecoveryMarker,
    uses_file_uri: bool,
    creation: &mut Option<CreationWitness>,
) -> Result<Execution> {
    if current != expected {
        return Err(stale());
    }
    if steps.is_empty()
        || steps.len() > MAX_STEPS
        || steps.iter().map(|step| step.sql.len()).sum::<usize>() > MAX_PLAN_SQL
    {
        return Err(limit());
    }
    if steps.iter().any(|step| step.policy != EXECUTION_POLICY) {
        return Err(unsupported());
    }
    check_write_context(connection, uses_file_uri)?;
    connection
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(db_error)?;
    let mut receipts = vec![
        StepResult {
            state: StepState::NotRun,
            error: None
        };
        steps.len()
    ];
    if let Err(error) = verify_baselines(connection, steps, expected, uses_file_uri) {
        if connection.execute_batch("ROLLBACK").is_ok() {
            return Err(error);
        }
        return Ok(Execution {
            outcome: Outcome::Unknown,
            steps: receipts,
        });
    }
    for (index, step) in steps.iter().enumerate() {
        let altering_view = matches!(step.change.action, Action::AlterView { .. });
        let execution = validate_step(connection, step).and_then(|()| {
            if altering_view {
                views::replace(connection, step, &mut receipts[index].state)
            } else {
                connection
                    .execute(&step.sql, [])
                    .map(|_| ())
                    .map_err(statement_error)
            }
        });
        if let Err(error) = execution {
            return Ok(finish_without_commit(connection, receipts, index, &error));
        }
        receipts[index].state = StepState::Confirmed;
        if matches!(step.change.action, Action::CreateView { .. })
            && let Err(error) = views::validate_created(connection, step)
        {
            return Ok(finish_without_commit(connection, receipts, index, &error));
        }
    }
    let created = CreationWitness::capture(connection, steps, uses_file_uri);
    match connection.execute_batch("COMMIT") {
        Ok(()) => {
            *creation = created;
            Ok(Execution {
                outcome: Outcome::Succeeded,
                steps: receipts,
            })
        }
        Err(error) => {
            let may_have_committed = connection.is_autocommit();
            let error = db_error(error);
            let rolled_back = !may_have_committed && connection.execute_batch("ROLLBACK").is_ok();
            for receipt in &mut receipts {
                receipt.state = if rolled_back {
                    StepState::RolledBack
                } else {
                    StepState::Unconfirmed
                };
                receipt.error = Some(error.code().to_string());
            }
            Ok(Execution {
                outcome: if rolled_back {
                    Outcome::Failed
                } else {
                    Outcome::Unknown
                },
                steps: receipts,
            })
        }
    }
}

fn verify_baselines(
    connection: &Connection,
    steps: &[Step],
    expected: &RecoveryMarker,
    uses_file_uri: bool,
) -> Result<()> {
    if file_scope(connection)? != expected.scope {
        return Err(stale());
    }
    for step in steps {
        if step.change.action.is_strict_create()
            && connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
                     WHERE name=?1 COLLATE NOCASE AND type IN ('table','view','index'))",
                    [&step.target.name],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db_error)?
        {
            return Err(sqarvo_driver_api::schema::name_conflict());
        }
        let current = snapshot(connection, step.target.clone(), uses_file_uri)?;
        if current.target != step.target || current.guard()? != step.guard {
            return Err(stale());
        }
        if current.actions.get(step.change.action.operation()) != Some(&Availability::Available) {
            return Err(unsupported());
        }
    }
    Ok(())
}

fn validate_step(connection: &Connection, step: &Step) -> Result<()> {
    if step.target.catalog != MAIN_DATABASE
        || step.target.schema.is_some()
        || (step.target.kind == SchemaKind::View) != step.change.action.is_view()
        || step.change.database != MAIN_DATABASE
        || step.change.table != step.target.name
        || matches!(
            step.change.action,
            Action::CreateTable {
                if_not_exists: true,
                ..
            } | Action::DropTable { if_exists: true }
        )
    {
        return Err(unsupported());
    }
    let syntax = crate::ddl::syntax();
    let inspection = inspect_locked(connection, &step.change)?;
    if !matches!(
        check_inspection(&step.change, &inspection, &syntax)?,
        Effect::Apply
    ) {
        return Err(unsupported());
    }
    let compiled = if matches!(step.change.action, Action::AlterView { .. }) {
        views::compile_locked(connection, &step.change)?
    } else {
        compile(&step.change, &syntax)?
    };
    if compiled.sql != step.sql {
        return Err(unsupported());
    }
    Ok(())
}

fn finish_without_commit(
    connection: &Connection,
    mut receipts: Vec<StepResult>,
    rejected: usize,
    error: &Error,
) -> Execution {
    // No COMMIT was sent. Some SQLite errors already rolled back the transaction.
    let rolled_back = connection.is_autocommit() || connection.execute_batch("ROLLBACK").is_ok();
    for receipt in &mut receipts[..rejected] {
        receipt.state = if rolled_back {
            StepState::RolledBack
        } else {
            StepState::Unconfirmed
        };
    }
    receipts[rejected] = StepResult {
        state: match (receipts[rejected].state, rolled_back) {
            (StepState::Confirmed, true) => StepState::RolledBack,
            (StepState::Confirmed, false) => StepState::Unconfirmed,
            _ => StepState::Rejected,
        },
        error: Some(error.code().to_string()),
    };
    Execution {
        outcome: if rolled_back {
            Outcome::Failed
        } else {
            Outcome::Unknown
        },
        steps: receipts,
    }
}

struct TextBudget(usize);

impl TextBudget {
    fn text(&mut self, row: &Row<'_>, index: usize) -> Result<String> {
        self.optional_text(row, index)?
            .ok_or_else(|| Error::internal("SQLite omitted required schema data"))
    }

    fn optional_text(&mut self, row: &Row<'_>, index: usize) -> Result<Option<String>> {
        let value = row.get_ref(index).map_err(db_error)?;
        if value == rusqlite::types::ValueRef::Null {
            return Ok(None);
        }
        let text = value
            .as_str()
            .map_err(|_| Error::internal("SQLite returned invalid schema text"))?;
        self.0 = self.0.checked_sub(text.len()).ok_or_else(limit)?;
        Ok(Some(text.to_owned()))
    }
}

fn bounded<T>(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    mut read: impl FnMut(&Row<'_>) -> Result<T>,
) -> Result<Vec<T>> {
    let mut statement = connection.prepare(sql).map_err(db_error)?;
    let mut rows = statement.query(params).map_err(db_error)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        if result.len() >= MAX_GROUP_ITEMS {
            return Err(limit());
        }
        result.push(read(row)?);
    }
    Ok(result)
}

pub(crate) fn active_transaction() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_ALREADY_ACTIVE,
        "SQLite structure operations require an idle session",
    )
}

fn limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::SCHEMA_LIMIT,
        "SQLite structure operation exceeds its budget",
    )
}

fn db_error(error: rusqlite::Error) -> Error {
    map_sqlite_error(error, "SQLite structure operation failed")
}

fn statement_error(error: rusqlite::Error) -> Error {
    if matches!(error, rusqlite::Error::SqlInputError { .. })
        || matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation | rusqlite::ErrorCode::Unknown)
        )
    {
        Error::failed_precondition(
            ErrorCode::from_static("schema.statement_rejected"),
            "SQLite rejected the schema statement",
        )
    } else {
        db_error(error)
    }
}

#[cfg(test)]
mod tests;
