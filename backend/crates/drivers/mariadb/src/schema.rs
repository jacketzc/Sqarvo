//! MariaDB structure reads and strict CREATE on an existing session actor.

use std::collections::BTreeMap;
use std::time::Duration;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row, Value};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::ddl::compiler::compile;
use sqarvo_driver_api::ddl::{Acknowledgment, Action, Change, Inspection};
use sqarvo_driver_api::schema::{
    self, ACTIONS, Availability, DefaultValue, Dependency, Execution, IndexPart, MAX_GROUP_ITEMS,
    MAX_SNAPSHOT_BYTES, Outcome, RecoveryMarker, SchemaColumn, SchemaConstraint, SchemaIndex,
    SchemaKind, SchemaTarget, Snapshot, Step, StepResult, StepState,
};

use crate::error::{map_error, server_code};
use crate::metadata::quote_identifier;

const RETIRE: ErrorCode = ErrorCode::from_static("mariadb.schema_session_retired");

const GROUP_QUERY_LIMIT: usize = MAX_GROUP_ITEMS + 1;
const CREATE: &str = "create_table";
const READ_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum Request {
    Snapshot(SchemaTarget),
    Inspect(Change),
    Apply(Vec<Step>, RecoveryMarker),
    RecoveryMarker,
    RecoveryStopped(RecoveryMarker),
}

pub(crate) enum Reply {
    Snapshot(Box<Snapshot>),
    Inspection(Inspection),
    Execution(Execution),
    RecoveryMarker(RecoveryMarker),
    RecoveryStopped(bool),
}

pub(crate) async fn handle(conn: &mut Conn, request: Request) -> (Result<Reply>, bool) {
    let result = match request {
        Request::Snapshot(target) => snapshot(conn, target)
            .await
            .map(|snapshot| Reply::Snapshot(Box::new(snapshot))),
        Request::Inspect(change) => inspect(conn, change).await.map(Reply::Inspection),
        Request::Apply(steps, marker) => match apply(conn, steps, marker).await {
            Ok(applied) => return (Ok(Reply::Execution(applied.execution)), applied.retire),
            Err(error) => Err(error),
        },
        Request::RecoveryMarker => recovery_marker(conn).await.map(Reply::RecoveryMarker),
        Request::RecoveryStopped(marker) => recovery_stopped(conn, marker)
            .await
            .map(Reply::RecoveryStopped),
    };
    let retire = result.as_ref().is_err_and(|error| error.code() == RETIRE);
    (result, retire)
}

fn map(error: mysql_async::Error) -> Error {
    map_error(
        error,
        "MariaDB could not read or verify the requested structure",
    )
}

fn limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::SCHEMA_LIMIT,
        "MariaDB structure metadata exceeds its budget",
    )
}

pub(crate) fn transaction_active() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_ALREADY_ACTIVE,
        "End the MariaDB transaction before using the structure service",
    )
}

fn retired(error: mysql_async::Error) -> Error {
    Error::failed_precondition(
        RETIRE,
        "MariaDB did not acknowledge structure session cleanup",
    )
    .with_source(error)
}

fn target_name(target: &SchemaTarget) -> String {
    format!(
        "{}.{}",
        quote_identifier(&target.catalog),
        quote_identifier(&target.name)
    )
}

fn validate_target(target: &SchemaTarget) -> Result<()> {
    if target.schema.is_some()
        || [&target.catalog, &target.name].into_iter().any(|name| {
            name.is_empty()
                || name.chars().count() > 64
                || name.chars().any(char::is_control)
                || name.ends_with(' ')
        })
        || matches!(
            target.catalog.to_ascii_lowercase().as_str(),
            "information_schema" | "mysql" | "performance_schema" | "sys" | "sqarvo_guard"
        )
    {
        return Err(schema::unsupported());
    }
    Ok(())
}

#[derive(Default)]
struct Budget(usize);

impl Budget {
    fn account(&mut self, size: usize) -> Result<()> {
        self.0 = self.0.saturating_add(size);
        if self.0 > MAX_SNAPSHOT_BYTES {
            return Err(limit());
        }
        Ok(())
    }

    async fn rows(
        &mut self,
        conn: &mut Conn,
        sql: &str,
        target: &SchemaTarget,
    ) -> Result<Vec<Row>> {
        let mut result = conn
            .exec_iter(
                format!("{sql} LIMIT {GROUP_QUERY_LIMIT}"),
                (&target.catalog, &target.name),
            )
            .await
            .map_err(map)?;
        let mut rows = Vec::new();
        while let Some(row) = result.next().await.map_err(map)? {
            let size = (0..row.len()).fold(0usize, |size, index| {
                size.saturating_add(match row.as_ref(index) {
                    Some(Value::Bytes(value)) => value.len(),
                    _ => 16,
                })
            });
            if rows.len() >= MAX_GROUP_ITEMS || self.account(size).is_err() {
                result.drop_result().await.map_err(map)?;
                return Err(limit());
            }
            rows.push(row);
        }
        Ok(rows)
    }
}

fn value<T: mysql_async::prelude::FromValue>(row: &Row, column: &str) -> Result<T> {
    row.get_opt(column)
        .and_then(std::result::Result::ok)
        .ok_or_else(|| Error::internal("MariaDB returned incomplete or invalid schema metadata"))
}

fn properties(row: &Row, keys: &[(&str, &str)]) -> Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    for (field, key) in keys {
        if let Some(text) = value::<Option<String>>(row, field)? {
            found.insert((*key).into(), text);
        }
    }
    Ok(found)
}

fn default_value(raw: Option<String>, generated: bool) -> DefaultValue {
    match raw {
        _ if generated => DefaultValue::Absent,
        None => DefaultValue::Absent,
        Some(raw) if raw.eq_ignore_ascii_case("NULL") => DefaultValue::Null,
        Some(raw) if raw.starts_with('\'') && raw.ends_with('\'') => DefaultValue::Constant(raw),
        Some(raw) if raw.parse::<i128>().is_ok() => DefaultValue::Constant(raw),
        Some(raw) if is_decimal_literal(&raw) => DefaultValue::Constant(raw),
        Some(raw) if raw.to_ascii_lowercase().starts_with("current_timestamp(") => {
            DefaultValue::Expression(raw)
        }
        Some(raw) => DefaultValue::Native(raw),
    }
}

fn is_decimal_literal(raw: &str) -> bool {
    let raw = raw.strip_prefix('-').unwrap_or(raw);
    raw.split_once('.').is_some_and(|(integer, fraction)| {
        !integer.is_empty()
            && !fraction.is_empty()
            && integer
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
    })
}

enum Definition {
    Absent,
    Present(String),
}

async fn show_definition(conn: &mut Conn, target: &SchemaTarget) -> Result<Definition> {
    let kind = match target.kind {
        SchemaKind::Table => "TABLE",
        SchemaKind::View => "VIEW",
    };
    let sql = format!(
        "SET STATEMENT lock_wait_timeout=5 FOR SHOW CREATE {kind} {}",
        target_name(target)
    );
    match conn.query_first::<Row, _>(sql).await {
        Ok(Some(row)) => {
            let definition: String = row
                .get_opt(1)
                .and_then(std::result::Result::ok)
                .ok_or_else(|| Error::internal("MariaDB returned an invalid native definition"))?;
            if definition.len() > MAX_SNAPSHOT_BYTES {
                return Err(limit());
            }
            if target.kind == SchemaKind::Table && !definition.starts_with("CREATE TABLE ") {
                return Err(schema::unsupported());
            }
            Ok(Definition::Present(definition))
        }
        Ok(None) => Err(Error::internal("MariaDB returned no native definition")),
        Err(error) if server_code(&error) == Some(1146) && target.kind == SchemaKind::Table => {
            Ok(Definition::Absent)
        }
        Err(error) => Err(map(error)),
    }
}

#[derive(Debug)]
struct SessionSettings {
    catalog: Option<String>,
    version: String,
    mode: String,
    autocommit: bool,
    transaction: bool,
    case: u8,
}

impl SessionSettings {
    async fn read(conn: &mut Conn) -> Result<Self> {
        let (catalog, version, mode, autocommit, transaction, case) = conn
            .query_first(
                "SELECT DATABASE(), VERSION(), @@SESSION.sql_mode, @@SESSION.autocommit, \
                        @@SESSION.in_transaction, @@GLOBAL.lower_case_table_names",
            )
            .await
            .map_err(map)?
            .ok_or_else(schema::unsupported)?;
        Ok(Self {
            catalog,
            version,
            mode,
            autocommit,
            transaction,
            case,
        })
    }

    fn idle(&self) -> Result<()> {
        if self.transaction || !self.autocommit {
            return Err(transaction_active());
        }
        Ok(())
    }

    fn verified_create_mode(&self) -> bool {
        // The shared compiler emits MySQL string escapes and an explicit InnoDB option.
        let flags: Vec<_> = self.mode.split(',').collect();
        flags.contains(&"NO_ENGINE_SUBSTITUTION")
            && (flags.contains(&"STRICT_TRANS_TABLES") || flags.contains(&"STRICT_ALL_TABLES"))
            && flags.iter().all(|flag| {
                matches!(
                    *flag,
                    "STRICT_TRANS_TABLES"
                        | "STRICT_ALL_TABLES"
                        | "NO_ENGINE_SUBSTITUTION"
                        | "ERROR_FOR_DIVISION_BY_ZERO"
                        | "NO_AUTO_CREATE_USER"
                        | "NO_ZERO_DATE"
                        | "NO_ZERO_IN_DATE"
                        | "ONLY_FULL_GROUP_BY"
                )
            })
    }
}

async fn create_settings(
    conn: &mut Conn,
    target: &SchemaTarget,
    settings: &SessionSettings,
) -> Result<Option<String>> {
    type Mode = (
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        bool,
        bool,
        bool,
        bool,
        bool,
    );
    if target.kind != SchemaKind::Table
        || settings.catalog.as_deref() != Some(target.catalog.as_str())
        || settings.case != 0
        || !settings.version.starts_with("11.8.6-MariaDB")
        || !settings.verified_create_mode()
    {
        return Ok(None);
    }

    let mode: Option<Mode> = conn
        .query_first(
            "SELECT @@character_set_client, @@character_set_connection, @@character_set_results,
                    @@enforce_storage_engine, @@GLOBAL.wsrep_provider, @@explicit_defaults_for_timestamp,
                    @@foreign_key_checks, @@innodb_strict_mode, @@tx_read_only, @@GLOBAL.read_only",
        )
        .await
        .map_err(map)?;
    let Some((
        client,
        connection,
        results,
        engine,
        provider,
        timestamps,
        keys,
        strict,
        read_only,
        global_read_only,
    )) = mode
    else {
        return Ok(None);
    };
    if client != "utf8mb4"
        || connection != "utf8mb4"
        || results.as_deref() != Some("utf8mb4")
        || engine
            .as_deref()
            .is_some_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case("InnoDB"))
        || (!provider.is_empty() && provider != "none")
        || !timestamps
        || !keys
        || !strict
        || read_only
        || global_read_only
    {
        return Ok(None);
    }
    Ok(Some(schema::hash(settings.mode.as_bytes())))
}

async fn privilege(conn: &mut Conn, target: &SchemaTarget, action: &str) -> Result<Availability> {
    let (account, role): (String, Option<String>) = conn
        .query_first("SELECT CURRENT_USER(), CURRENT_ROLE()")
        .await
        .map_err(map)?
        .ok_or_else(schema::unsupported)?;
    let Some((user, host)) = account.rsplit_once('@') else {
        return Ok(Availability::Unknown);
    };
    if user.is_empty() || [user, host].iter().any(|part| part.contains(['\'', '\\'])) {
        return Ok(Availability::Unknown);
    }
    let grantee = format!("'{user}'@'{host}'");
    let has_privilege: Option<bool> = conn
        .exec_first(
            "SELECT EXISTS (
               SELECT 1 FROM information_schema.USER_PRIVILEGES
                WHERE BINARY GRANTEE = ? AND PRIVILEGE_TYPE = ?
               UNION ALL
               SELECT 1 FROM information_schema.SCHEMA_PRIVILEGES
                WHERE BINARY GRANTEE = ? AND PRIVILEGE_TYPE = ? AND BINARY TABLE_SCHEMA = ?
               UNION ALL
               SELECT 1 FROM information_schema.TABLE_PRIVILEGES
                WHERE BINARY GRANTEE = ? AND PRIVILEGE_TYPE = ?
                  AND BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?
             )",
            (
                &grantee,
                action,
                &grantee,
                action,
                &target.catalog,
                &grantee,
                action,
                &target.catalog,
                &target.name,
            ),
        )
        .await
        .map_err(map)?;
    Ok(match (has_privilege, role) {
        (Some(true), _) => Availability::Available,
        (Some(false), None) => Availability::PermissionDenied,
        _ => Availability::Unknown,
    })
}

async fn absence(
    conn: &mut Conn,
    target: SchemaTarget,
    settings: &SessionSettings,
) -> Result<Snapshot> {
    let (charset, collation): (String, String) = conn
        .exec_first(
            "SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME
             FROM information_schema.SCHEMATA WHERE BINARY SCHEMA_NAME = BINARY ?",
            (&target.catalog,),
        )
        .await
        .map_err(map)?
        .ok_or_else(schema::unsupported)?;
    let mut snapshot = Snapshot::new(target, false);
    snapshot
        .options
        .insert("catalog_character_set".into(), charset);
    snapshot
        .options
        .insert("catalog_collation".into(), collation);
    snapshot
        .coverage
        .insert("existence".into(), Availability::Available);
    snapshot
        .coverage
        .insert("dependencies".into(), Availability::Unknown);
    snapshot.actions = actions();
    let availability = match create_settings(conn, &snapshot.target, settings).await? {
        Some(context) => {
            snapshot.concurrency = Some(context);
            privilege(conn, &snapshot.target, "CREATE").await?
        }
        None => Availability::Unknown,
    };
    snapshot.actions.insert(CREATE.into(), availability);
    snapshot.check_budget()?;
    Ok(snapshot)
}

fn actions() -> BTreeMap<String, Availability> {
    ACTIONS
        .into_iter()
        .map(|action| (action.into(), Availability::NotImplemented))
        .collect()
}

async fn snapshot(conn: &mut Conn, target: SchemaTarget) -> Result<Snapshot> {
    validate_target(&target)?;
    let settings = SessionSettings::read(conn).await?;
    settings.idle()?;
    tokio::time::timeout(READ_TIMEOUT, read_snapshot(conn, target, &settings))
        .await
        .map_err(|_| {
            // The actor has proved that any transaction belongs to this read.
            // Close the connection if the protocol cannot finish in time.
            Error::new(
                RETIRE,
                sqarvo_common::ErrorCategory::Timeout,
                "MariaDB structure reading exceeded its deadline",
            )
        })?
}

async fn read_snapshot(
    conn: &mut Conn,
    target: SchemaTarget,
    settings: &SessionSettings,
) -> Result<Snapshot> {
    match show_definition(conn, &target).await? {
        Definition::Absent => return absence(conn, target, settings).await,
        Definition::Present(ref definition)
            if target.kind == SchemaKind::Table
                && !crate::metadata::is_local_table_definition(definition) =>
        {
            // A connection engine may expose a connection string in its DDL. Only identity is
            // returned when the full definition cannot establish local storage.
            let mut snapshot = Snapshot::new(target, true);
            snapshot
                .coverage
                .insert("existence".into(), Availability::Available);
            snapshot
                .coverage
                .insert("native_definition".into(), Availability::Unknown);
            snapshot
                .coverage
                .insert("coherence".into(), Availability::Unknown);
            snapshot.actions = actions();
            return Ok(snapshot);
        }
        Definition::Present(_) => {}
    }
    // SHOW CREATE alone releases its lock after the statement. A zero-row read pins
    // the base object with a native metadata lock until this private read transaction ends.
    conn.query_drop("START TRANSACTION READ ONLY")
        .await
        .map_err(retired)?;
    let complete = crate::metadata::native_definition_complete(&settings.mode);
    let result = read_locked(conn, target, complete).await;
    conn.query_drop("ROLLBACK").await.map_err(retired)?;
    result
}

async fn read_locked(conn: &mut Conn, target: SchemaTarget, complete: bool) -> Result<Snapshot> {
    conn.query_drop(format!(
        "SET STATEMENT lock_wait_timeout=5 FOR SELECT * FROM {} LIMIT 0",
        target_name(&target)
    ))
    .await
    .map_err(map)?;
    let Definition::Present(definition) = show_definition(conn, &target).await? else {
        return Err(schema::stale());
    };
    if target.kind == SchemaKind::Table && !crate::metadata::is_local_table_definition(&definition)
    {
        return Err(schema::stale());
    }

    let mut budget = Budget::default();
    budget.account(definition.len())?;
    let mut snapshot = Snapshot::new(target, true);
    snapshot.actions = actions();
    snapshot.coverage = [
        ("existence".into(), Availability::Available),
        ("coherence".into(), Availability::Available),
        (
            "native_definition".into(),
            if complete {
                Availability::Available
            } else {
                Availability::Unknown
            },
        ),
        ("columns".into(), Availability::Available),
        ("default_declaration_origin".into(), Availability::Unknown),
        ("dependencies".into(), Availability::Unknown),
    ]
    .into();
    snapshot.columns = read_columns(conn, &snapshot.target, &mut budget).await?;
    if snapshot.columns.is_empty() {
        return Err(schema::stale());
    }
    if snapshot.target.kind == SchemaKind::Table {
        read_table_details(conn, &mut snapshot, &mut budget).await?;
        let availability = privilege(conn, &snapshot.target, "ALTER").await?;
        snapshot
            .coverage
            .insert("field_editing".into(), availability);
    } else {
        read_view_options(conn, &mut snapshot, &mut budget).await?;
    }
    snapshot.stable_definition = Some(crate::query_edit::stable_definition(&definition));
    snapshot.native_definition = Some(definition);
    snapshot.check_budget()?;
    Ok(snapshot)
}

async fn read_columns(
    conn: &mut Conn,
    target: &SchemaTarget,
    budget: &mut Budget,
) -> Result<Vec<SchemaColumn>> {
    budget
        .rows(
            conn,
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, DATA_TYPE,
                    CAST(CHARACTER_MAXIMUM_LENGTH AS CHAR) AS CHARACTER_MAXIMUM_LENGTH,
                    CAST(NUMERIC_PRECISION AS CHAR) AS NUMERIC_PRECISION,
                    CAST(NUMERIC_SCALE AS CHAR) AS NUMERIC_SCALE,
                    CAST(DATETIME_PRECISION AS CHAR) AS DATETIME_PRECISION,
                    CHARACTER_SET_NAME, COLLATION_NAME, COLUMN_COMMENT, EXTRA,
                    IS_GENERATED, GENERATION_EXPRESSION
               FROM information_schema.COLUMNS
              WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
              ORDER BY ORDINAL_POSITION",
            target,
        )
        .await?
        .iter()
        .map(|row| {
            let mut properties = properties(
                row,
                &[
                    ("DATA_TYPE", "data_type"),
                    ("CHARACTER_MAXIMUM_LENGTH", "character_length"),
                    ("NUMERIC_PRECISION", "numeric_precision"),
                    ("NUMERIC_SCALE", "numeric_scale"),
                    ("DATETIME_PRECISION", "datetime_precision"),
                    ("CHARACTER_SET_NAME", "character_set"),
                    ("COLLATION_NAME", "collation"),
                    ("COLUMN_COMMENT", "comment"),
                    ("EXTRA", "extra"),
                    ("IS_GENERATED", "is_generated"),
                    ("GENERATION_EXPRESSION", "generation_expression"),
                ],
            )?;
            let extra = value::<String>(row, "EXTRA")?;
            let identity = extra.eq_ignore_ascii_case("auto_increment");
            let generated = value::<String>(row, "IS_GENERATED")? != "NEVER";
            properties.insert(
                "design_locked".into(),
                (generated || (!extra.is_empty() && !identity)).to_string(),
            );
            properties.insert("identity".into(), identity.to_string());
            Ok(SchemaColumn {
                name: value(row, "COLUMN_NAME")?,
                declared_type: value(row, "COLUMN_TYPE")?,
                nullable: match value::<String>(row, "IS_NULLABLE")?.as_str() {
                    "YES" => Some(true),
                    "NO" => Some(false),
                    _ => None,
                },
                default: default_value(
                    value(row, "COLUMN_DEFAULT")?,
                    value::<String>(row, "IS_GENERATED")? == "ALWAYS",
                ),
                properties,
            })
        })
        .collect()
}

async fn read_table_details(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    budget: &mut Budget,
) -> Result<()> {
    let target = &snapshot.target;
    let options = budget
        .rows(
            conn,
            "SELECT t.ENGINE, t.ROW_FORMAT, t.TABLE_COLLATION, t.TABLE_COMMENT, t.CREATE_OPTIONS,
                    t.TABLE_TYPE,
                    (SELECT MAX(c.CHARACTER_SET_NAME)
                       FROM information_schema.COLLATION_CHARACTER_SET_APPLICABILITY AS c
                      WHERE BINARY c.COLLATION_NAME = BINARY t.TABLE_COLLATION
                         OR BINARY CONCAT(c.CHARACTER_SET_NAME, '_', c.COLLATION_NAME)
                            = BINARY t.TABLE_COLLATION
                     HAVING COUNT(DISTINCT c.CHARACTER_SET_NAME) = 1) AS CHARACTER_SET_NAME
                FROM information_schema.TABLES AS t
               WHERE BINARY t.TABLE_SCHEMA = BINARY ? AND BINARY t.TABLE_NAME = BINARY ?",
            target,
        )
        .await?;
    let [options] = options.as_slice() else {
        return Err(schema::stale());
    };
    if !matches!(
        value::<String>(options, "TABLE_TYPE")?.as_str(),
        "BASE TABLE" | "SYSTEM VERSIONED"
    ) {
        return Err(schema::stale());
    }
    snapshot.options = properties(
        options,
        &[
            ("ENGINE", "engine"),
            ("ROW_FORMAT", "row_format"),
            ("CHARACTER_SET_NAME", "character_set"),
            ("TABLE_COLLATION", "collation"),
            ("TABLE_COMMENT", "comment"),
            ("CREATE_OPTIONS", "create_options"),
        ],
    )?;
    snapshot.indexes = read_indexes(conn, target, budget).await?;
    if let Some(primary) = snapshot
        .indexes
        .iter()
        .find(|index| index.name == "PRIMARY")
    {
        snapshot.primary_key = primary
            .parts
            .iter()
            .map(|part| part.column.clone().ok_or_else(schema::unsupported))
            .collect::<Result<_>>()?;
    }
    snapshot.constraints = read_constraints(conn, target, budget).await?;
    snapshot.coverage.extend([
        ("indexes".into(), Availability::Available),
        ("primary_key".into(), Availability::Available),
        ("constraints".into(), Availability::Available),
        ("options".into(), Availability::Available),
    ]);
    let triggers = budget
        .rows(
            conn,
            "SELECT TRIGGER_NAME
               FROM information_schema.TRIGGERS
              WHERE BINARY EVENT_OBJECT_SCHEMA = BINARY ? AND BINARY EVENT_OBJECT_TABLE = BINARY ?
              ORDER BY BINARY TRIGGER_NAME",
            target,
        )
        .await?;
    for row in triggers {
        let name: String = value(&row, "TRIGGER_NAME")?;
        let definition = crate::metadata::show_create(conn, "TRIGGER", &target.catalog, &name)
            .await?
            .text;
        budget.account(definition.len())?;
        snapshot.dependencies.push(Dependency {
            kind: "trigger".into(),
            name,
            native_definition: Some(definition),
        });
    }
    if snapshot
        .options
        .get("engine")
        .is_some_and(|engine| engine == "InnoDB")
    {
        snapshot.concurrency = crate::query_edit::table_id(conn, &target.catalog, &target.name)
            .await
            .map(|id| id.to_string());
    }
    Ok(())
}

async fn read_view_options(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    budget: &mut Budget,
) -> Result<()> {
    let rows = budget
        .rows(
            conn,
            "SELECT CHECK_OPTION, IS_UPDATABLE, SECURITY_TYPE,
                    CHARACTER_SET_CLIENT, COLLATION_CONNECTION, ALGORITHM
               FROM information_schema.VIEWS
              WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?",
            &snapshot.target,
        )
        .await?;
    if let [row] = rows.as_slice() {
        snapshot.options = properties(
            row,
            &[
                ("CHECK_OPTION", "check_option"),
                ("IS_UPDATABLE", "is_updatable"),
                ("SECURITY_TYPE", "security_type"),
                ("CHARACTER_SET_CLIENT", "character_set_client"),
                ("COLLATION_CONNECTION", "collation_connection"),
                ("ALGORITHM", "algorithm"),
            ],
        )?;
        snapshot
            .coverage
            .insert("options".into(), Availability::Available);
    } else {
        snapshot
            .coverage
            .insert("options".into(), Availability::Unknown);
    }
    for group in ["primary_key", "indexes", "constraints"] {
        snapshot
            .coverage
            .insert(group.into(), Availability::Unsupported);
    }
    Ok(())
}

async fn read_indexes(
    conn: &mut Conn,
    target: &SchemaTarget,
    budget: &mut Budget,
) -> Result<Vec<SchemaIndex>> {
    let rows = budget
        .rows(
            conn,
            "SELECT INDEX_NAME, NON_UNIQUE, INDEX_TYPE, COMMENT, INDEX_COMMENT, IGNORED,
                    COLUMN_NAME, COLLATION, CAST(SUB_PART AS CHAR) AS SUB_PART
               FROM information_schema.STATISTICS
              WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
              ORDER BY BINARY INDEX_NAME, SEQ_IN_INDEX",
            target,
        )
        .await?;
    let mut indexes: Vec<SchemaIndex> = Vec::new();
    for row in rows {
        let name = value::<String>(&row, "INDEX_NAME")?;
        if indexes.last().is_none_or(|index| index.name != name) {
            indexes.push(SchemaIndex {
                name,
                unique: Some(value::<u8>(&row, "NON_UNIQUE")? == 0),
                properties: properties(
                    &row,
                    &[
                        ("INDEX_TYPE", "index_type"),
                        ("COMMENT", "engine_comment"),
                        ("INDEX_COMMENT", "comment"),
                        ("IGNORED", "ignored"),
                    ],
                )?,
                parts: Vec::new(),
                native_definition: None,
            });
        }
        if let Some(index) = indexes.last_mut() {
            index.parts.push(IndexPart {
                column: value(&row, "COLUMN_NAME")?,
                properties: properties(
                    &row,
                    &[("COLLATION", "order"), ("SUB_PART", "prefix_length")],
                )?,
            });
        }
    }
    Ok(indexes)
}

async fn read_constraints(
    conn: &mut Conn,
    target: &SchemaTarget,
    budget: &mut Budget,
) -> Result<Vec<SchemaConstraint>> {
    let rows = budget
        .rows(
            conn,
            "SELECT tc.CONSTRAINT_NAME, tc.CONSTRAINT_TYPE, k.COLUMN_NAME,
                    k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME,
                    fk.UPDATE_RULE, fk.DELETE_RULE, fk.MATCH_OPTION, ck.CHECK_CLAUSE
               FROM information_schema.TABLE_CONSTRAINTS AS tc
               LEFT JOIN information_schema.KEY_COLUMN_USAGE AS k
                 ON BINARY k.TABLE_SCHEMA = BINARY tc.TABLE_SCHEMA
                AND BINARY k.TABLE_NAME = BINARY tc.TABLE_NAME
                AND BINARY k.CONSTRAINT_NAME = BINARY tc.CONSTRAINT_NAME
               LEFT JOIN information_schema.REFERENTIAL_CONSTRAINTS AS fk
                 ON tc.CONSTRAINT_TYPE = 'FOREIGN KEY'
                AND BINARY fk.CONSTRAINT_SCHEMA = BINARY tc.TABLE_SCHEMA
                AND BINARY fk.TABLE_NAME = BINARY tc.TABLE_NAME
                AND BINARY fk.CONSTRAINT_NAME = BINARY tc.CONSTRAINT_NAME
               LEFT JOIN information_schema.CHECK_CONSTRAINTS AS ck
                 ON tc.CONSTRAINT_TYPE = 'CHECK'
                AND BINARY ck.CONSTRAINT_SCHEMA = BINARY tc.TABLE_SCHEMA
                AND BINARY ck.TABLE_NAME = BINARY tc.TABLE_NAME
                AND BINARY ck.CONSTRAINT_NAME = BINARY tc.CONSTRAINT_NAME
              WHERE BINARY tc.TABLE_SCHEMA = BINARY ? AND BINARY tc.TABLE_NAME = BINARY ?
              ORDER BY BINARY tc.CONSTRAINT_TYPE, BINARY tc.CONSTRAINT_NAME, k.ORDINAL_POSITION",
            target,
        )
        .await?;
    let mut constraints: Vec<SchemaConstraint> = Vec::new();
    for row in rows {
        let name = value::<String>(&row, "CONSTRAINT_NAME")?;
        let kind = value::<String>(&row, "CONSTRAINT_TYPE")?;
        if constraints.last().is_none_or(|constraint| {
            constraint.name.as_deref() != Some(name.as_str()) || constraint.kind != kind
        }) {
            constraints.push(SchemaConstraint {
                properties: properties(
                    &row,
                    &[
                        ("REFERENCED_TABLE_SCHEMA", "referenced_catalog"),
                        ("REFERENCED_TABLE_NAME", "referenced_table"),
                        ("UPDATE_RULE", "on_update"),
                        ("DELETE_RULE", "on_delete"),
                        ("MATCH_OPTION", "match"),
                        ("CHECK_CLAUSE", "expression"),
                    ],
                )?,
                kind,
                name: Some(name),
                columns: Vec::new(),
                referenced_columns: Vec::new(),
            });
        }
        if let Some(constraint) = constraints.last_mut()
            && let Some(column) = value::<Option<String>>(&row, "COLUMN_NAME")?
        {
            constraint.columns.push(column);
            if constraint.kind == "FOREIGN KEY" {
                constraint
                    .referenced_columns
                    .push(value(&row, "REFERENCED_COLUMN_NAME")?);
            }
        }
    }
    Ok(constraints)
}

fn strict_create(change: &Change) -> bool {
    matches!(
        change.action,
        Action::CreateTable {
            if_not_exists: false,
            ..
        }
    )
}

fn destination(change: &Change) -> SchemaTarget {
    SchemaTarget {
        catalog: change.database.clone(),
        schema: None,
        kind: SchemaKind::Table,
        name: change.table.clone(),
    }
}

fn require_create(snapshot: &Snapshot) -> Result<()> {
    if snapshot.exists {
        return Err(schema::stale());
    }
    match snapshot.actions.get(CREATE) {
        Some(Availability::Available) => Ok(()),
        Some(Availability::PermissionDenied) => Err(Error::new(
            ErrorCode::METADATA_PERMISSION_DENIED,
            sqarvo_common::ErrorCategory::PermissionDenied,
            "MariaDB has not granted CREATE on the target",
        )),
        _ => Err(schema::unsupported()),
    }
}

async fn inspect(conn: &mut Conn, change: Change) -> Result<Inspection> {
    if !strict_create(&change) {
        return Err(schema::unsupported());
    }
    let snapshot = snapshot(conn, destination(&change)).await?;
    require_create(&snapshot)?;
    Ok(Inspection {
        table: None,
        destination_exists: false,
        // This statement adds an independent table under native name arbitration.
        // Database-wide views and routines that might use its name remain unknown.
        dependencies_known: false,
        native_additive: true,
    })
}

struct Applied {
    execution: Execution,
    retire: bool,
}

async fn apply(conn: &mut Conn, steps: Vec<Step>, marker: RecoveryMarker) -> Result<Applied> {
    const MAX_STEPS: usize = 8;
    const MAX_PLAN_SQL: usize = 128 * 1024;
    if steps.is_empty()
        || steps.len() > MAX_STEPS
        || steps.iter().map(|step| step.sql.len()).sum::<usize>() > MAX_PLAN_SQL
    {
        return Err(limit());
    }
    SessionSettings::read(conn).await?.idle()?;
    if recovery_marker(conn).await? != marker {
        return Err(schema::stale());
    }
    let previous: u64 = conn
        .query_first("SELECT @@SESSION.lock_wait_timeout")
        .await
        .map_err(map)?
        .ok_or_else(schema::unsupported)?;
    if previous > 5 {
        conn.query_drop("SET SESSION lock_wait_timeout=5")
            .await
            .map_err(retired)?;
    }
    let execution = execute_steps(conn, steps).await;
    let retire = execution.outcome == Outcome::Unknown
        || execution
            .steps
            .iter()
            .any(|step| step.error.as_deref() == Some(RETIRE.as_str()))
        || (previous > 5
            && conn
                .exec_drop("SET SESSION lock_wait_timeout = ?", (previous,))
                .await
                .is_err());
    Ok(Applied { execution, retire })
}

async fn execute_steps(conn: &mut Conn, steps: Vec<Step>) -> Execution {
    let count = steps.len();
    let mut results = Vec::with_capacity(count);
    let mut outcome = Outcome::Succeeded;
    for step in steps {
        let (state, error) = match check_step(conn, &step).await {
            Err(error) => (StepState::NotRun, Some(error)),
            Ok(()) => match crate::ddl::execute(conn, &step.sql).await {
                Acknowledgment::Confirmed => (StepState::Confirmed, None),
                Acknowledgment::Rejected(error) => (StepState::Rejected, Some(error)),
                Acknowledgment::Unconfirmed(error) => (StepState::Unconfirmed, Some(error)),
            },
        };
        let done = results.len();
        results.push(StepResult {
            state,
            error: error.map(|error| error.code().as_str().into()),
        });
        if state != StepState::Confirmed {
            outcome = match state {
                StepState::Unconfirmed => Outcome::Unknown,
                _ if done == 0 => Outcome::Failed,
                _ => Outcome::Partial,
            };
            break;
        }
    }
    results.resize_with(count, || StepResult {
        state: StepState::NotRun,
        error: None,
    });
    Execution {
        outcome,
        steps: results,
    }
}

async fn check_step(conn: &mut Conn, step: &Step) -> Result<()> {
    if !strict_create(&step.change)
        || destination(&step.change) != step.target
        || compile(&step.change, &crate::ddl::syntax())?.sql != step.sql
    {
        return Err(schema::unsupported());
    }
    let observed = snapshot(conn, step.target.clone()).await?;
    require_create(&observed)?;
    if step.guard != observed.guard()? {
        return Err(schema::stale());
    }
    Ok(())
}

async fn recovery_marker(conn: &mut Conn) -> Result<RecoveryMarker> {
    type Identity = (
        String,
        Option<String>,
        String,
        String,
        u32,
        u32,
        String,
        String,
        Option<String>,
    );
    let identity: Option<Identity> = conn
        .query_first(
            "SELECT VERSION(), @@GLOBAL.server_uid, @@GLOBAL.hostname, @@GLOBAL.datadir,
                    @@GLOBAL.port, @@GLOBAL.server_id, USER(), CURRENT_USER(), @@proxy_user",
        )
        .await
        .map_err(map)?;
    let Some((version, Some(uid), host, dir, port, server_id, login, account, None)) = identity
    else {
        return Err(schema::unsupported());
    };
    let Some((username, _)) = account.rsplit_once('@') else {
        return Err(schema::unsupported());
    };
    if !version.contains("MariaDB")
        || uid.is_empty()
        || username.is_empty()
        || login.rsplit_once('@').map(|(name, _)| name) != Some(username)
    {
        return Err(schema::unsupported());
    }
    let worker = conn.id();
    let process_user: Option<String> = conn
        .exec_first(
            "SELECT USER FROM information_schema.PROCESSLIST WHERE ID = ?",
            (worker,),
        )
        .await
        .map_err(map)?;
    if process_user.as_deref() != Some(username) {
        return Err(schema::unsupported());
    }
    let mut scope = Vec::new();
    for part in [
        "mariadb.schema.recovery.v1",
        &uid,
        &host,
        &dir,
        &port.to_string(),
        &server_id.to_string(),
        &account,
    ] {
        scope.extend_from_slice(&(part.len() as u64).to_be_bytes());
        scope.extend_from_slice(part.as_bytes());
    }
    Ok(RecoveryMarker {
        scope: schema::hash(&scope),
        worker: worker.to_string(),
    })
}

async fn recovery_stopped(conn: &mut Conn, marker: RecoveryMarker) -> Result<bool> {
    let now = recovery_marker(conn).await?;
    if now.scope != marker.scope || now.worker == marker.worker {
        return Ok(false);
    }
    let id = marker
        .worker
        .parse::<u32>()
        .map_err(|_| schema::unsupported())?;
    let alive: Option<bool> = conn
        .exec_first(
            "SELECT EXISTS(SELECT 1 FROM information_schema.PROCESSLIST WHERE ID = ?)",
            (id,),
        )
        .await
        .map_err(map)?;
    Ok(alive == Some(false))
}
