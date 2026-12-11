//! A bounded read on the existing MariaDB structure actor.

use std::time::{Duration, Instant};

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Value};
use sqarvo_common::{Error, ErrorCategory, Result};
use sqarvo_driver_api::schema::{SchemaKind, SchemaTarget};
use sqarvo_driver_api::view_preview::{
    self, Checked, Flavor, MAX_BYTES, MAX_COLUMNS, MAX_ROWS, Output, Request, State, TIME_BUDGET,
};

use crate::engine::Engine;

use super::{
    Definition, RETIRE, SessionSettings, map, quote_identifier, retired, server_code,
    show_definition, target_name, validate_target,
};

pub(super) fn supports_mode(settings: &SessionSettings, catalog: &str) -> bool {
    settings.catalog.as_deref() == Some(catalog)
        && settings.case == 0
        && settings.version.starts_with("11.8.6-MariaDB")
        && settings.verified_write_mode()
        && !matches!(
            catalog,
            "information_schema" | "mysql" | "performance_schema" | "sys" | "sqarvo_guard"
        )
}

pub(super) async fn run(conn: &mut Conn, request: &Request) -> Result<Output> {
    if Engine::on(conn) == Engine::MySql {
        return Err(view_preview::unsupported());
    }
    if request.is_cancelled() {
        return Ok(Output::empty(State::Cancelled));
    }
    let deadline = Instant::now() + TIME_BUDGET;
    let checked = view_preview::check(request, Flavor::MariaDb)?;
    tokio::time::timeout(
        TIME_BUDGET + Duration::from_secs(3),
        verify_and_read(conn, &checked, request, deadline),
    )
    .await
    .map_err(|_| {
        Error::new(
            RETIRE,
            ErrorCategory::Timeout,
            "MariaDB did not confirm view preview cleanup before the session deadline",
        )
    })?
}

async fn verify_and_read(
    conn: &mut Conn,
    checked: &Checked<'_>,
    request: &Request,
    deadline: Instant,
) -> Result<Output> {
    let settings = SessionSettings::read(conn).await?;
    settings.idle()?;
    if !supports_mode(&settings, &request.catalog) {
        return Err(view_preview::unsupported());
    }
    let mode: Option<(bool, bool)> = conn
        .query_first(
            "SELECT @@character_set_client = 'utf8mb4' AND @@character_set_connection = 'utf8mb4'
                AND COALESCE(@@character_set_results = 'utf8mb4', FALSE)
                AND @@GLOBAL.init_connect = '' AND @@GLOBAL.wsrep_provider IN ('', 'none')
                AND @@innodb_table_locks, @@tx_read_only",
        )
        .await
        .map_err(map)?;
    let Some((true, already_readonly)) = mode else {
        return Err(view_preview::unsupported());
    };

    verify_local_engines(conn, checked).await?;
    let sources = match_sources(conn, checked, &request.catalog).await?;
    if let Some(output) = before_dispatch(request, deadline) {
        return Ok(output);
    }
    if !already_readonly {
        conn.query_drop("SET SESSION TRANSACTION READ ONLY")
            .await
            .map_err(retired)?;
    }
    let result = lock_and_read(conn, checked, request, &sources, deadline).await;
    if !already_readonly {
        conn.query_drop("SET SESSION TRANSACTION READ WRITE")
            .await
            .map_err(retired)?;
    }
    result
}

async fn verify_local_engines(conn: &mut Conn, checked: &Checked<'_>) -> Result<()> {
    if checked.sources.is_empty() {
        return Ok(());
    }
    // Opening a table lock must not invoke an engine that can contact files or
    // remote servers, even if another session replaced an object just before LOCK.
    let local_only: Option<bool> = conn
        .query_first(
            "SELECT NOT EXISTS (
            SELECT 1 FROM information_schema.PLUGINS
            WHERE PLUGIN_TYPE = 'STORAGE ENGINE' AND PLUGIN_STATUS = 'ACTIVE'
              AND UPPER(PLUGIN_NAME) NOT IN ('CSV','MEMORY','ARIA','MYISAM','MRG_MYISAM',
                'SQL_SEQUENCE','INNODB','PERFORMANCE_SCHEMA','SEQUENCE','PARTITION','BLACKHOLE')
        )",
        )
        .await
        .map_err(map)?;
    if local_only != Some(true) {
        return Err(view_preview::unsupported());
    }
    Ok(())
}

async fn match_sources(
    conn: &mut Conn,
    checked: &Checked<'_>,
    catalog: &str,
) -> Result<Vec<SchemaTarget>> {
    let mut targets = Vec::new();
    for source in &checked.sources {
        if targets
            .iter()
            .any(|target: &SchemaTarget| target.name == source.name)
        {
            continue;
        }
        let target = SchemaTarget {
            catalog: catalog.to_owned(),
            schema: None,
            kind: SchemaKind::Table,
            name: source.name.clone(),
        };
        validate_target(&target)?;
        require_local_table(conn, &target).await?;
        targets.push(target);
    }
    Ok(targets)
}

pub(super) async fn require_local_table(conn: &mut Conn, target: &SchemaTarget) -> Result<()> {
    let native = show_definition(conn, target).await?;
    if !matches!(native, Definition::Present(definition) if crate::metadata::is_local_table_definition(&definition))
    {
        return Err(view_preview::unsupported());
    }
    let generated = Engine::on(conn).generated();
    let ordinary: Option<bool> = conn
        .exec_first(
            format!(
                "SELECT (TABLE_TYPE = 'BASE TABLE' AND ENGINE = 'InnoDB')
            AND NOT EXISTS (SELECT 1 FROM information_schema.COLUMNS
                WHERE BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?
                    AND {generated} <> 'NEVER')
        FROM information_schema.TABLES WHERE BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?"
            ),
            (&target.catalog, &target.name, &target.catalog, &target.name),
        )
        .await
        .map_err(map)?;
    if ordinary != Some(true) {
        return Err(view_preview::unsupported());
    }
    Ok(())
}

async fn lock_and_read(
    conn: &mut Conn,
    checked: &Checked<'_>,
    request: &Request,
    sources: &[SchemaTarget],
    deadline: Instant,
) -> Result<Output> {
    if sources.is_empty() {
        return read(conn, &checked.sql, request, deadline).await;
    }
    let mut locks: Vec<String> = sources
        .iter()
        .map(|target| format!("{} READ", target_name(target)))
        .collect();
    for source in &checked.sources {
        if let Some(alias) = source.alias.as_deref()
            && alias != source.name
        {
            locks.push(format!(
                "{}.{} AS {} READ",
                quote_identifier(&request.catalog),
                quote_identifier(&source.name),
                quote_identifier(alias)
            ));
        }
    }
    let statement = format!("LOCK TABLES {} WAIT 3", locks.join(", "));
    let result = match conn.query_drop(statement).await {
        Ok(()) => read_locked(conn, checked, request, sources, deadline).await,
        Err(error) => Err(map(error)),
    };
    conn.query_drop("UNLOCK TABLES").await.map_err(retired)?;
    result
}

async fn read_locked(
    conn: &mut Conn,
    checked: &Checked<'_>,
    request: &Request,
    sources: &[SchemaTarget],
    deadline: Instant,
) -> Result<Output> {
    // Perform the decisive checks after acquiring native metadata locks. A view
    // supplied by a same-name replacement cannot pass the base-table check.
    for target in sources {
        require_local_table(conn, target).await?;
    }
    let mut output = read(conn, &checked.sql, request, deadline).await?;
    if output.columns.is_some() {
        output.source_tables = sources.iter().map(|target| target.name.clone()).collect();
    }
    Ok(output)
}

fn before_dispatch(request: &Request, deadline: Instant) -> Option<Output> {
    if request.is_cancelled() {
        Some(Output::empty(State::Cancelled))
    } else if Instant::now() >= deadline {
        Some(Output::empty(State::TimedOut))
    } else {
        None
    }
}

async fn read(conn: &mut Conn, sql: &str, request: &Request, deadline: Instant) -> Result<Output> {
    if let Some(output) = before_dispatch(request, deadline) {
        return Ok(output);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let statement = conn
        .prep(format!(
            "SET STATEMENT max_statement_time={:.3} FOR {sql}",
            remaining.as_secs_f64().max(0.001)
        ))
        .await
        .map_err(map)?;
    let columns = statement.columns();
    let row_bytes = columns
        .iter()
        .map(|column| column.column_length() as usize + 32)
        .sum::<usize>();
    let metadata_bytes = columns
        .iter()
        .map(|column| column.name_ref().len() + 128)
        .sum::<usize>();
    let result = if !(1..=MAX_COLUMNS).contains(&columns.len()) {
        Err(view_preview::limit())
    } else if row_bytes
        .saturating_mul(MAX_ROWS + 1)
        .saturating_add(metadata_bytes)
        > MAX_BYTES
    {
        // Bound the physical wire drain before executing, including cleanup.
        Ok(Output {
            columns: Some(crate::value::map_columns(&columns).0),
            rows: Vec::new(),
            state: State::ByteLimit,
            source_tables: Vec::new(),
        })
    } else if let Some(output) = before_dispatch(request, deadline) {
        Ok(output)
    } else {
        collect(conn, &statement, &columns, metadata_bytes).await
    };
    conn.close(statement).await.map_err(retired)?;
    result
}

async fn collect(
    conn: &mut Conn,
    statement: &mysql_async::Statement,
    metadata: &[mysql_async::Column],
    mut accepted_bytes: usize,
) -> Result<Output> {
    let (columns, plans) = crate::value::map_columns(metadata);
    let mut native = match conn.exec_iter(statement, ()).await {
        Ok(native) => native,
        Err(error) if server_code(&error) == Some(1969) => {
            return Ok(Output::empty(State::TimedOut));
        }
        Err(error) => return Err(map(error)),
    };
    let mut rows = Vec::new();
    let mut state = loop {
        let row = match native.next().await {
            Ok(Some(row)) => row,
            Ok(None) => break State::Complete,
            Err(error) if server_code(&error) == Some(1969) => break State::TimedOut,
            Err(error) => return Err(map(error)),
        };
        if rows.len() == MAX_ROWS {
            break State::RowLimit;
        }
        accepted_bytes += (0..row.len())
            .map(|i| match row.as_ref(i) {
                Some(Value::Bytes(bytes)) => bytes.len() + 32,
                _ => 32,
            })
            .sum::<usize>();
        if accepted_bytes > MAX_BYTES {
            break State::ByteLimit;
        }
        rows.push(crate::value::map_row(&row, &plans));
    };
    if let Err(error) = native.drop_result().await {
        if server_code(&error) != Some(1969) {
            return Err(map(error));
        }
        state = State::TimedOut;
    }
    Ok(Output {
        columns: Some(columns),
        rows,
        state,
        source_tables: Vec::new(),
    })
}
