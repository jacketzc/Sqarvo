use crate::engine::{Engine, reserved_catalog, with_mysql_lock_timeout};
use mysql_async::{Conn, prelude::Queryable};
use sqarvo_common::{Error, ErrorCode, Result, SessionId};
use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName, QueryEditTarget};
use sqarvo_sql_analysis::{DirectProjection, Profile};

use crate::metadata::{columns, primary_key, quote_identifier};
use crate::table_data::WriteTarget;

/// Identify the candidate base table on the execution connection.
pub(crate) async fn prepare(
    conn: &mut Conn,
    session_id: SessionId,
    sql: &str,
) -> Option<(DirectProjection, QueryEditTarget)> {
    // Avoid preflighting statements that cannot be editable.
    DirectProjection::parse(sql, Profile::MariaDefault)?;
    let engine = Engine::on(conn);
    let read_only_setting = engine.transaction_read_only();
    let (catalog, mode, read_only): (Option<String>, String, bool) = conn
        .query_first(format!(
            "SELECT DATABASE(), @@SESSION.sql_mode, {read_only_setting}"
        ))
        .await
        .ok()??;
    if read_only {
        return None;
    }
    let projection = DirectProjection::parse(sql, Profile::from_maria_mode(&mode).ok()?)?;
    let catalog = projection.catalog.clone().or(catalog)?;
    if engine == Engine::MySql && reserved_catalog(&catalog) {
        return None;
    }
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
    let engine = Engine::on(conn);
    if engine == Engine::MySql && !crate::metadata::native_columns_visible(conn).await.ok()? {
        return None;
    }
    let table_id = table_id(conn, catalog, &name.name).await?;
    let qualified = format!(
        "{}.{}",
        quote_identifier(catalog),
        quote_identifier(&name.name)
    );
    let (_, definition): (String, String) = with_mysql_lock_timeout(conn, 5, async |conn| {
        conn.query_first(format!("SHOW CREATE TABLE {qualified}"))
            .await
            .map_err(|error| crate::error::map_error(error, "Could not read the table definition"))
    })
    .await
    .ok()??;
    if !definition.starts_with("CREATE TABLE ") {
        return None;
    }
    Some(format!("{table_id}\n{}", stable_definition(&definition)))
}

/// Decode the original `InnoDB` identity from the driver-private query generation.
pub(crate) fn version_table_id(version: &str) -> Option<u64> {
    version.split_once('\n')?.0.parse().ok()
}

pub(crate) async fn table_id(conn: &mut Conn, catalog: &str, name: &str) -> Option<u64> {
    let catalog_table = Engine::on(conn).innodb_tables();
    conn.exec_first(
        format!("SELECT i.TABLE_ID FROM information_schema.{catalog_table} i
          JOIN information_schema.TABLES t ON BINARY i.NAME = BINARY CONCAT(t.TABLE_SCHEMA, '/', t.TABLE_NAME)
         WHERE BINARY t.TABLE_SCHEMA = BINARY ? AND BINARY t.TABLE_NAME = BINARY ?
           AND t.TABLE_TYPE = 'BASE TABLE' AND t.ENGINE = 'InnoDB'"),
        (catalog, name)
    ).await.ok()?
}

// SHOW CREATE prints the next automatic ID as a table option. Its value
// changes with ordinary inserts. Strip only the token immediately after ENGINE,
// where MariaDB prints this option, and leave quoted defaults and comments alone.
pub(crate) fn stable_definition(ddl: &str) -> String {
    let unchanged = || ddl.to_owned();
    if !ddl.starts_with("CREATE TABLE ") || !ddl.contains(" AUTO_INCREMENT=") {
        return unchanged();
    }
    let Some(offset) = table_options_offset(ddl) else {
        return unchanged();
    };
    let options = &ddl[offset..];
    let Some((engine, value)) = options
        .strip_prefix(") ENGINE=")
        .and_then(|options| options.split_once(" AUTO_INCREMENT="))
    else {
        return unchanged();
    };
    if !matches!(engine, "InnoDB" | "Aria" | "MyISAM" | "MEMORY") {
        return unchanged();
    }
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || !matches!(value.as_bytes().get(digits), Some(b' ') | None) {
        return unchanged();
    }
    format!("{}) ENGINE={engine}{}", &ddl[..offset], &value[digits..])
}

fn table_options_offset(ddl: &str) -> Option<usize> {
    use sqlparser::dialect::MySqlDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};

    // SHOW CREATE starts the definition's closing parenthesis in the first
    // column. The tokenizer keeps lookalike text in a quoted name or literal opaque.
    let tokens = Tokenizer::new(&MySqlDialect {}, ddl)
        .tokenize_with_location()
        .ok()?;
    let mut depth = 0usize;
    for token in tokens {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let location = token.span.start;
                    if location.column != 1 {
                        return None;
                    }
                    let previous_lines = usize::try_from(location.line.checked_sub(1)?).ok()?;
                    return Some(
                        ddl.split_inclusive('\n')
                            .take(previous_lines)
                            .map(str::len)
                            .sum(),
                    );
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) async fn verify(
    conn: &mut Conn,
    target: &QueryEditTarget,
    actual: &WriteTarget,
) -> Result<()> {
    if target.object != actual.object {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The write target differs from the base table proven by the query",
        ));
    }
    // The actual target is already pinned by the write transaction. Verify
    // its generation while that same lock covers row comparison and DML.
    let columns = target
        .columns
        .iter()
        .map(|c| quote_identifier(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    conn.query_drop(format!(
        "SELECT {columns} FROM {} LIMIT 0",
        actual.qualified
    ))
    .await
    .map_err(|err| crate::error::map_error(err, "Could not verify query edit columns"))?;
    if current_version(conn, &actual.object).await.as_deref() == Some(&target.version) {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "The MariaDB table identity or definition is unavailable or changed. Refresh the query before applying edits",
        ))
    }
}

pub(crate) async fn verify_autocommit(conn: &mut Conn) -> Result<()> {
    if Engine::on(conn).idle_autocommit(conn).await? {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TRANSACTION_ALREADY_ACTIVE,
            "The query session has an unmanaged transaction or disabled autocommit",
        ))
    }
}
