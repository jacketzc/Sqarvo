use rusqlite::{Connection, Statement};
use sqarvo_common::{Error, ErrorCode, Result, SessionId};
use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName, QueryEditTarget};
use sqarvo_sql_analysis::{DirectProjection, Profile};

pub(crate) fn generation(connection: &Connection) -> Option<String> {
    connection
        .pragma_query_value(Some("main"), "schema_version", |r| r.get::<_, i64>(0))
        .ok()
        .map(|v| v.to_string())
}

pub(crate) fn prove(
    connection: &Connection,
    statement: &Statement<'_>,
    session_id: SessionId,
    sql: &str,
) -> Option<QueryEditTarget> {
    let projection = DirectProjection::parse(sql, Profile::SQLite)?;
    if projection
        .catalog
        .as_deref()
        .is_some_and(|name| !name.eq_ignore_ascii_case("main"))
        || connection.is_readonly("main").ok()?
        || connection
            .pragma_query_value(None, "query_only", |r| r.get::<_, bool>(0))
            .ok()?
    {
        return None;
    }
    let version = generation(connection)?;
    let mut origins = statement.columns_with_metadata();
    let first = origins.next()?;
    let table = first.table_name()?.to_owned();
    let mut output_names = std::collections::HashSet::new();
    if !table.eq_ignore_ascii_case(&projection.table) {
        return None;
    }
    let origins = std::iter::once(first)
        .chain(origins)
        .map(|column| {
            (column.database_name()? == "main"
                && column.table_name()? == table
                && output_names.insert(column.name().to_ascii_lowercase()))
            .then(|| column.origin_name().map(str::to_owned))
            .flatten()
        })
        .collect::<Option<Vec<_>>>()?;
    if !projection.matches_columns(&origins) {
        return None;
    }
    let regular = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 AND type='table' AND name NOT LIKE 'sqlite_%')
         AND NOT EXISTS(SELECT 1 FROM pragma_table_xinfo(?1, 'main') WHERE hidden <> 0)",
        [&table],
        |row| row.get::<_, bool>(0),
    ).ok()?;
    if !regular {
        return None;
    }
    let object = ObjectRef {
        qualified_name: QualifiedName::new(Some("main".into()), None, table),
        session_id,
        kind: ObjectKind::Table,
    };
    let columns = crate::metadata::columns(connection, &object).ok()?;
    let primary_key = crate::metadata::primary_key(connection, &object).ok()?;
    QueryEditTarget::from_origins(object, &columns, primary_key, &origins, version)
}

pub(crate) fn verify(connection: &Connection, target: &QueryEditTarget) -> Result<()> {
    if generation(connection).as_deref() == Some(&target.version) {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The SQLite schema changed since this query ran. Refresh the query before applying edits",
        ))
    }
}
