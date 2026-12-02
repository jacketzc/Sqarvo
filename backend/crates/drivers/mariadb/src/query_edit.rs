use mysql_async::{Conn, prelude::Queryable};
use sqarvo_common::{Error, ErrorCode, Result, SessionId};
use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName, QueryEditTarget};
use sqarvo_sql_analysis::{DirectProjection, Profile};

use crate::metadata::{columns, primary_key, quote_identifier};

/// Identify the candidate base table on the execution connection.
pub(crate) async fn prepare(
    conn: &mut Conn,
    session_id: SessionId,
    sql: &str,
) -> Option<(DirectProjection, QueryEditTarget)> {
    // Avoid preflighting statements that cannot be editable.
    DirectProjection::parse(sql, Profile::MariaDefault)?;
    let (catalog, mode, read_only): (Option<String>, String, bool) = conn
        .query_first("SELECT DATABASE(), @@SESSION.sql_mode, @@SESSION.tx_read_only")
        .await
        .ok()??;
    if read_only {
        return None;
    }
    let projection = DirectProjection::parse(sql, Profile::from_maria_mode(&mode).ok()?)?;
    let catalog = projection.catalog.clone().or(catalog)?;
    let object = ObjectRef {
        session_id,
        qualified_name: QualifiedName::new(Some(catalog), None, &projection.table),
        kind: ObjectKind::Table,
    };
    Some((
        projection,
        QueryEditTarget {
            object,
            columns: Vec::new(),
            primary_key: sqarvo_driver_api::PrimaryKey {
                columns: Vec::new(),
            },
            can_delete: false,
            version: String::new(),
        },
    ))
}

pub(crate) async fn lock_source(
    conn: &mut Conn,
    (projection, mut target): (DirectProjection, QueryEditTarget),
) -> Option<(DirectProjection, QueryEditTarget)> {
    let name = &target.object.qualified_name;
    let catalog = name.catalog.as_deref()?;
    let qualified = format!(
        "{}.{}",
        quote_identifier(catalog),
        quote_identifier(&name.name)
    );
    // Pin the same table the real SELECT will use. The caller holds this
    // transaction across execution and cursor retirement.
    let columns = columns(conn, &target.object).await.ok()?;
    let names = columns
        .iter()
        .map(|col| quote_identifier(&col.name))
        .collect::<Vec<_>>()
        .join(", ");
    conn.query_drop(format!("SELECT {names} FROM {qualified} LIMIT 0"))
        .await
        .ok()?;
    target.version = current_version(conn, &target.object).await?;
    target.columns = crate::metadata::columns(conn, &target.object).await.ok()?;
    target.primary_key = primary_key(conn, &target.object).await.ok()?;
    (!target.primary_key.is_empty()).then_some((projection, target))
}

pub(crate) async fn can_prove(conn: &mut Conn, target: &QueryEditTarget) -> bool {
    current_version(conn, &target.object).await.is_some()
}

pub(crate) fn prove(
    candidate: Option<(DirectProjection, QueryEditTarget)>,
    native: &[mysql_async::Column],
) -> Option<QueryEditTarget> {
    let (projection, target) = candidate?;
    let name = &target.object.qualified_name;
    let mut output_names = std::collections::HashSet::new();
    let origins = native
        .iter()
        .map(|column| {
            let origin = column.org_name_str();
            if column.schema_str().as_ref() != name.catalog.as_deref()?
                || column.org_table_str().as_ref() != name.name
                || origin.is_empty()
                || !output_names.insert(column.name_str().to_ascii_lowercase())
            {
                return None;
            }
            Some(origin.into_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    if !projection.matches_columns(&origins) {
        return None;
    }
    QueryEditTarget::from_origins(
        target.object,
        &target.columns,
        target.primary_key,
        &origins,
        target.version,
    )
}

async fn current_version(conn: &mut Conn, object: &ObjectRef) -> Option<String> {
    let name = &object.qualified_name;
    let catalog = name.catalog.as_deref()?;
    // InnoDB's table ID distinguishes an identically named replacement. The
    // native definition additionally detects in-place schema changes.
    let (table_id,): (u64,) = conn.exec_first(
        "SELECT i.TABLE_ID FROM information_schema.INNODB_SYS_TABLES i
          JOIN information_schema.TABLES t ON BINARY i.NAME = BINARY CONCAT(t.TABLE_SCHEMA, '/', t.TABLE_NAME)
         WHERE BINARY t.TABLE_SCHEMA = BINARY ? AND BINARY t.TABLE_NAME = BINARY ?
           AND t.TABLE_TYPE = 'BASE TABLE' AND t.ENGINE = 'InnoDB'",
        (catalog, &name.name)
    ).await.ok()??;
    let qualified = format!(
        "{}.{}",
        quote_identifier(catalog),
        quote_identifier(&name.name)
    );
    let (_, definition): (String, String) = conn
        .query_first(format!("SHOW CREATE TABLE {qualified}"))
        .await
        .ok()??;
    if !definition.starts_with("CREATE TABLE ") {
        return None;
    }
    Some(format!("{table_id}\n{}", stable_definition(&definition)))
}

// SHOW CREATE prints the next automatic ID as a table option. Its value
// changes with ordinary inserts. Strip only the token immediately after ENGINE,
// where MariaDB prints this option, and leave quoted defaults and comments alone.
fn stable_definition(ddl: &str) -> String {
    let Some((columns, options)) = ddl.split_once("\n) ENGINE=") else {
        return ddl.to_owned();
    };
    let Some((engine, options)) = options.split_once(" AUTO_INCREMENT=") else {
        return ddl.to_owned();
    };
    if engine != "InnoDB" {
        return ddl.to_owned();
    }
    let digits = options.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || !matches!(options.as_bytes().get(digits), Some(b' ') | None) {
        return ddl.to_owned();
    }
    format!("{columns}\n) ENGINE={engine}{}", &options[digits..])
}

pub(crate) async fn verify(
    conn: &mut Conn,
    target: &QueryEditTarget,
    qualified: &str,
) -> Result<()> {
    // A read in the existing write transaction acquires its metadata lock.
    // Hold it across verification, row comparison and the existing DML path.
    let columns = target
        .columns
        .iter()
        .map(|c| quote_identifier(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    conn.query_drop(format!("SELECT {columns} FROM {qualified} LIMIT 0"))
        .await
        .map_err(|err| crate::error::map_error(err, "Could not lock query edit target"))?;
    if current_version(conn, &target.object).await.as_deref() == Some(&target.version) {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The MariaDB table identity or definition is unavailable or changed. Refresh the query before applying edits",
        ))
    }
}

pub(crate) async fn verify_autocommit(conn: &mut Conn) -> Result<()> {
    let state = conn
        .query_first::<(bool, bool), _>("SELECT @@SESSION.in_transaction, @@SESSION.autocommit")
        .await
        .map_err(|err| crate::error::map_error(err, "Could not verify MariaDB transaction mode"))?;
    if state == Some((false, true)) {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TRANSACTION_ALREADY_ACTIVE,
            "The query session has an unmanaged transaction or disabled autocommit",
        ))
    }
}
