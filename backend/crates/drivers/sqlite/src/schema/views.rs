//! SQLite view changes use the enclosing actor's schema transaction.

use rusqlite::Connection;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::ddl::compiler::{Compiled, compile};
use sqarvo_driver_api::ddl::view::compile_alter;
use sqarvo_driver_api::ddl::{Action, Change, Inspection};
use sqarvo_driver_api::schema::{
    Availability, Snapshot, StepState, VIEW_ACTIONS, hash, unsupported,
};
use sqarvo_driver_api::view_preview::{Flavor, check_sql};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Token, Tokenizer};

use super::{
    MAIN_DATABASE, Step, TextBudget, bounded, check_write_context, db_error, file_scope,
    statement_error,
};

pub(super) fn stamp(connection: &Connection, snapshot: &mut Snapshot, uses_file_uri: bool) {
    snapshot
        .actions
        .extend(VIEW_ACTIONS.map(|action| (action.into(), Availability::Unsupported)));
    snapshot.view_query = snapshot
        .native_definition
        .as_deref()
        .and_then(|text| sqarvo_driver_api::ddl::view::native_query(text, &SQLiteDialect {}));
    if snapshot.target.catalog != MAIN_DATABASE {
        if snapshot.exists {
            stamp_alter(snapshot, Availability::Unsupported, Some("session"));
        }
        return;
    }
    if snapshot
        .view_query
        .as_deref()
        .is_some_and(|sql| check_sql(sql, MAIN_DATABASE, Flavor::Sqlite).is_ok())
    {
        snapshot
            .actions
            .insert("preview_view".into(), Availability::Available);
        snapshot
            .actions
            .insert("cancel_view_preview".into(), Availability::Available);
    }
    let action = if snapshot.exists {
        Action::DropView
    } else {
        Action::CreateView {
            query: String::new(),
        }
    };
    let operation = action.operation();
    let change = Change {
        database: snapshot.target.catalog.clone(),
        table: snapshot.target.name.clone(),
        action,
    };
    let write_context = check_write_context(connection, uses_file_uri);
    let inspection = write_context
        .as_ref()
        .ok()
        .and_then(|()| inspect(connection, &change).ok());
    let availability = match &write_context {
        Ok(())
            if inspection.as_ref().is_some_and(|inspection| {
                inspection.dependencies_known
                    && if snapshot.exists {
                        snapshot.view_query.is_some()
                    } else {
                        !inspection.destination_exists
                    }
            }) =>
        {
            Availability::Available
        }
        Err(error) if error.category() == ErrorCategory::PermissionDenied => {
            Availability::PermissionDenied
        }
        Err(_) | Ok(()) => Availability::Unknown,
    };
    snapshot.actions.insert(operation.into(), availability);
    if !snapshot.exists {
        return;
    }
    if let (Some(sequence), Ok(scope)) = (snapshot.catalog_sequence, file_scope(connection)) {
        snapshot.revision_identity = Some(hash(
            format!("sqlite-view-v1:{scope}:{}:{sequence}", snapshot.target.name).as_bytes(),
        ));
    }

    let (availability, reason) =
        alter_availability(connection, snapshot, write_context, inspection);
    stamp_alter(snapshot, availability, reason);
}

fn alter_availability(
    connection: &Connection,
    snapshot: &Snapshot,
    write_context: Result<()>,
    inspection: Option<Inspection>,
) -> (Availability, Option<&'static str>) {
    if let Err(error) = write_context {
        return if error.category() == ErrorCategory::PermissionDenied {
            (Availability::PermissionDenied, None)
        } else {
            (Availability::Unknown, Some("session"))
        };
    }
    if !inspection.is_some_and(|inspection| inspection.dependencies_known)
        || !no_opaque_dependents(connection, &snapshot.target.name).unwrap_or(false)
    {
        return (Availability::Unknown, Some("dependencies"));
    }

    let probe = Change {
        database: snapshot.target.catalog.clone(),
        table: snapshot.target.name.clone(),
        action: Action::AlterView {
            query: "SELECT 1".into(),
        },
    };
    if snapshot.view_query.is_some()
        && !snapshot.columns.is_empty()
        && snapshot
            .native_definition
            .as_deref()
            .is_some_and(|definition| {
                compile_alter(&probe, &crate::ddl::syntax(), definition).is_ok()
            })
    {
        (Availability::Available, None)
    } else {
        (Availability::Unsupported, Some("native_definition"))
    }
}

fn stamp_alter(snapshot: &mut Snapshot, availability: Availability, reason: Option<&str>) {
    snapshot.actions.insert("alter_view".into(), availability);
    if let Some(reason) = reason {
        snapshot
            .options
            .insert("alter_view_reason".into(), reason.into());
    }
}

pub(super) fn inspect(connection: &Connection, change: &Change) -> Result<Inspection> {
    if change.database != MAIN_DATABASE || change.table.to_ascii_lowercase().starts_with("sqlite_")
    {
        return Err(unsupported());
    }
    let (exists, occupied) = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'view' AND name = ?1 COLLATE NOCASE),
                EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type IN ('table','index') AND name = ?1 COLLATE NOCASE)",
        [&change.table],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(db_error)?;
    let no_dependents = no_view_dependents(connection, &change.table)?;
    let dependencies_known = no_dependents
        && (!matches!(change.action, Action::AlterView { .. })
            || no_opaque_dependents(connection, &change.table)?);
    Ok(Inspection {
        table: None,
        view_exists: Some(exists),
        destination_exists: occupied,
        dependencies_known,
        native_additive: false,
    })
}

fn no_opaque_dependents(connection: &Connection, name: &str) -> Result<bool> {
    // DROP VIEW removes attached triggers. Check the engine's attachment metadata.
    let attached: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
             WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE
             UNION ALL SELECT 1 FROM temp.sqlite_schema
             WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE)",
            [name],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if attached {
        return Ok(false);
    }

    // Built-in FTS modules store the name of an external content object in their
    // native definition, even though it never appears in a FROM clause. Unknown
    // modules may interpret their arguments in ways the driver cannot verify.
    let mut budget = TextBudget(sqarvo_driver_api::schema::MAX_SNAPSHOT_BYTES);
    let definitions = bounded(
        connection,
        // SQLite writes this canonical prefix to sqlite_schema for native virtual tables.
        "SELECT sql FROM main.sqlite_schema
         WHERE type = 'table' AND substr(sql, 1, 21) = 'CREATE VIRTUAL TABLE '
         UNION ALL
         SELECT sql FROM temp.sqlite_schema
         WHERE type = 'table' AND substr(sql, 1, 21) = 'CREATE VIRTUAL TABLE '
         LIMIT 513",
        [],
        |row| budget.text(row, 0),
    )?;
    Ok(definitions.iter().all(|sql| full_text_module(sql)) && !mentions_view(&definitions, name))
}

fn full_text_module(sql: &str) -> bool {
    let Ok(tokens) = Tokenizer::new(&SQLiteDialect {}, sql).tokenize() else {
        return false;
    };
    let mut tokens = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)));
    let using = tokens.find(|token| {
        matches!(token, Token::Word(word) if word.keyword == Keyword::USING && word.quote_style.is_none())
    });
    let module = match using.and_then(|_| tokens.next()) {
        Some(Token::Word(word)) => word.value.as_str(),
        Some(Token::SingleQuotedString(module)) => module,
        _ => return false,
    };
    ["fts3", "fts4", "fts5"]
        .iter()
        .any(|builtin| module.eq_ignore_ascii_case(builtin))
}

fn no_view_dependents(connection: &Connection, name: &str) -> Result<bool> {
    let mut budget = TextBudget(sqarvo_driver_api::schema::MAX_SNAPSHOT_BYTES);
    let definitions = bounded(
        connection,
        "SELECT sql FROM main.sqlite_schema
         WHERE type IN ('view','trigger') AND NOT(type = 'view' AND name = ?1 COLLATE NOCASE)
         UNION ALL
         SELECT sql FROM temp.sqlite_schema WHERE type IN ('view','trigger')
         LIMIT 513",
        [name],
        |row| budget.text(row, 0),
    )?;
    Ok(!mentions_view(&definitions, name))
}

fn mentions_view(definitions: &[String], name: &str) -> bool {
    // Native SQLite object names compare case-insensitively for ASCII. Include the
    // quoted spellings and conservative matches within comments or literals.
    let name = name.to_ascii_lowercase();
    let quoted = [
        format!("\"{}\"", name.replace('"', "\"\"")),
        format!("`{}`", name.replace('`', "``")),
        format!("'{}'", name.replace('\'', "''")),
        format!("[{name}]"),
    ];
    definitions.iter().any(|definition| {
        let definition = definition.to_ascii_lowercase();
        quoted.iter().any(|spelling| definition.contains(spelling))
            || definition.match_indices(&name).any(|(position, _)| {
                !definition[..position]
                    .chars()
                    .next_back()
                    .is_some_and(identifier_character)
                    && !definition[position + name.len()..]
                        .chars()
                        .next()
                        .is_some_and(identifier_character)
            })
    })
}

fn identifier_character(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$') || !ch.is_ascii()
}

/// Recompile with the exact view definition observed under the execution lock.
pub(super) fn compile_locked(connection: &Connection, change: &Change) -> Result<Compiled> {
    let mut budget = TextBudget(sqarvo_driver_api::schema::MAX_SNAPSHOT_BYTES);
    let definitions = bounded(
        connection,
        "SELECT sql FROM main.sqlite_schema WHERE type = 'view' AND name = ? COLLATE BINARY",
        [&change.table],
        |row| budget.text(row, 0),
    )?;
    let [definition] = definitions.as_slice() else {
        return Err(sqarvo_driver_api::schema::stale());
    };
    compile_alter(change, &crate::ddl::syntax(), definition)
}

/// Execute the two approved statements separately so a failed CREATE still records the prior DROP.
pub(super) fn replace(connection: &Connection, step: &Step, state: &mut StepState) -> Result<()> {
    let original_names: Vec<_> = prepare_projection(connection, &step.target.name)?
        .column_names()
        .map(str::to_owned)
        .collect();
    let drop = Change {
        database: step.change.database.clone(),
        table: step.change.table.clone(),
        action: Action::DropView,
    };
    let drop_sql = compile(&drop, &crate::ddl::syntax())?.sql;
    let create_sql = step
        .sql
        .strip_prefix(&drop_sql)
        .and_then(|sql| sql.strip_prefix(";\n"))
        .ok_or_else(unsupported)?;
    connection.execute(&drop_sql, []).map_err(statement_error)?;
    *state = StepState::Confirmed;
    connection
        .execute(create_sql, [])
        .map_err(statement_error)?;
    // TEMP views and triggers on other connections are invisible here. Keep the
    // published projection so their column references remain resolvable.
    if !prepare_projection(connection, &step.target.name)?
        .column_names()
        .eq(original_names.iter().map(String::as_str))
    {
        return Err(Error::failed_precondition(
            ErrorCode::from_static("schema.view_projection_changed"),
            "SQLite view changes must preserve the names and order of published columns",
        ));
    }
    Ok(())
}

pub(super) fn validate_created(connection: &Connection, step: &Step) -> Result<()> {
    prepare_projection(connection, &step.target.name).map(|_| ())
}

fn prepare_projection<'connection>(
    connection: &'connection Connection,
    name: &str,
) -> Result<rusqlite::Statement<'connection>> {
    let name = crate::table_data::quote_identifier(name);
    // SQLite accepts CREATE VIEW with unresolved sources. Resolve the projection
    // before COMMIT without stepping the statement or evaluating any rows.
    let statement = connection
        .prepare(&format!("SELECT * FROM main.{name} LIMIT 0"))
        .map_err(statement_error)?;
    if statement.column_count() == 0 {
        return Err(Error::failed_precondition(
            ErrorCode::SCHEMA_BLOCKED,
            "SQLite could not resolve the view projection",
        ));
    }
    Ok(statement)
}
