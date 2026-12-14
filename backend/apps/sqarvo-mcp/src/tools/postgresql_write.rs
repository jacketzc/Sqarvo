//! PostgreSQL eligibility and parameterized DML for a dedicated MCP write transaction.

use std::collections::{BTreeMap, BTreeSet};

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::{
    CatalogKind, Cell, Decimal, ExecutionStart, Filter, FilterOperator, IsolationLevel,
    ParameterizedExecuteRequest, TransactionOptions, Value,
};
use tokio::time::Instant;

use crate::policy::write::{WriteAction, WritePlan};
use crate::tools::write_preflight::WriteScope;

const SESSION: &str = r#"
SELECT pg_catalog.current_database()::text COLLATE pg_catalog."C" = $1,
       pg_catalog.current_setting('transaction_isolation') = 'read committed'
   AND pg_catalog.current_setting('transaction_read_only') = $2
   AND (native.version BETWEEN 150020 AND 159999
     OR native.version BETWEEN 160016 AND 169999
     OR native.version BETWEEN 170012 AND 179999
     OR native.version BETWEEN 180007 AND 189999
     OR (native.version BETWEEN 190000 AND 199999
         AND pg_catalog.split_part(pg_catalog.current_setting('server_version'), ' ', 1)
              OPERATOR(pg_catalog.~) '^19[.][0-9]+$'))
   AND pg_catalog.current_setting('max_identifier_length')::integer >= 63
   AND pg_catalog.current_setting('server_encoding') = 'UTF8'
   AND pg_catalog.current_setting('client_encoding') = 'UTF8'
   AND pg_catalog.current_setting('search_path') = 'pg_catalog, pg_temp'
   AND pg_catalog.current_schemas(false) = ARRAY['pg_catalog'::pg_catalog.name]
   AND pg_catalog.pg_my_temp_schema() = 0
   AND pg_catalog.current_setting('row_security') = 'on'
   AND pg_catalog.current_setting('session_replication_role') = 'origin'
   AND NOT pg_catalog.pg_is_in_recovery(),
       CURRENT_USER = SESSION_USER
   AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles AS r
       JOIN pg_catalog.pg_database AS d ON d.datname = pg_catalog.current_database()
       WHERE r.rolname = CURRENT_USER AND r.rolcanlogin AND r.oid <> d.datdba
       AND NOT (r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls))
   AND NOT pg_catalog.has_database_privilege(pg_catalog.current_database(), 'CREATE,TEMPORARY')
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace AS n
       WHERE pg_catalog.has_schema_privilege(n.oid, 'CREATE'))
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles AS r
       WHERE r.rolname <> CURRENT_USER AND pg_catalog.pg_has_role(r.oid, 'MEMBER'))
FROM (SELECT pg_catalog.current_setting('server_version_num')::integer AS version) AS native"#;

// pg_get_object_address retains a namespace object lock until transaction end.
// The admitted server versions make schema rename/drop take a conflicting
// namespace lock. PostgreSQL 19 release candidates share 190000 with 19.0,
// so require the stable version spelling. The relation lock alone cannot pin the name.
const PIN_SCHEMA: &str = "
SELECT address.objid::bigint
FROM pg_catalog.pg_get_object_address('schema', ARRAY[$1::text], ARRAY[]::text[]) AS address
WHERE address.classid = 'pg_catalog.pg_namespace'::pg_catalog.regclass AND address.objsubid = 0";

const CHECK_SCHEMA: &str = r#"
SELECT n.oid::bigint, pg_catalog.has_schema_privilege(n.oid, 'USAGE'),
       EXISTS (SELECT 1 FROM pg_catalog.pg_locks AS l
           WHERE l.pid = pg_catalog.pg_backend_pid() AND l.locktype = 'object' AND l.granted
           AND l.database = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database())
           AND l.classid = 'pg_catalog.pg_namespace'::pg_catalog.regclass
           AND l.objid = n.oid AND l.objsubid = 0 AND l.mode = 'AccessShareLock')
FROM (VALUES ($1::text)) AS requested(name)
LEFT JOIN pg_catalog.pg_namespace AS n
       ON n.nspname::text COLLATE pg_catalog."C" = requested.name"#;

const FIND_TABLE: &str = r#"
SELECT c.oid::bigint
FROM pg_catalog.pg_class AS c WHERE c.relnamespace = $1::bigint::oid
  AND c.relname::text COLLATE pg_catalog."C" = $2
  AND c.relkind = 'r' AND c.relpersistence = 'p'"#;

// Heap and B-tree use PostgreSQL's bootstrap OIDs. The column and index checks admit only
// built-in types, collations and default btree operator classes.
const CHECK_TABLE: &str = r#"
SELECT pg_catalog.has_schema_privilege(c.relnamespace, 'USAGE')
   AND ($3::text <> 'DELETE' OR pg_catalog.has_table_privilege(c.oid, 'DELETE'))
   AND c.relowner <> (SELECT r.oid FROM pg_catalog.pg_roles AS r WHERE r.rolname = CURRENT_USER),
       c.relkind = 'r' AND c.relpersistence = 'p' AND c.relam = 2
   AND c.reloftype = 0 AND NOT c.relispartition
   AND NOT (c.relhastriggers OR c.relhasrules OR c.relrowsecurity OR c.relforcerowsecurity)
   AND EXISTS (SELECT 1 FROM pg_catalog.pg_locks AS l
       WHERE l.pid = pg_catalog.pg_backend_pid() AND l.locktype = 'object' AND l.granted
       AND l.database = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database())
       AND l.classid = 'pg_catalog.pg_namespace'::pg_catalog.regclass
       AND l.objid = c.relnamespace AND l.objsubid = 0 AND l.mode = 'AccessShareLock')
   AND EXISTS (SELECT 1 FROM pg_catalog.pg_locks AS l
       WHERE l.pid = pg_catalog.pg_backend_pid() AND l.locktype = 'relation' AND l.granted
       AND l.database = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database())
       AND l.relation = c.oid AND l.mode = 'ShareRowExclusiveLock')
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_trigger AS t WHERE t.tgrelid = c.oid)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_rewrite AS r WHERE r.ev_class = c.oid)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_policy AS p WHERE p.polrelid = c.oid)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits AS i
       WHERE i.inhrelid = c.oid OR i.inhparent = c.oid)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint AS k
       WHERE k.confrelid = c.oid OR (k.conrelid = c.oid
       AND (k.contype NOT IN ('p', 'u', 'n') OR k.condeferrable)))
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_attrdef AS d WHERE d.adrelid = c.oid)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_attribute AS a
       WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
       AND (a.attgenerated <> '' OR a.attidentity <> ''
            OR a.atttypid NOT IN (16, 20, 21, 23, 25, 700, 701, 1043, 1700, 2950)
            OR a.attcollation NOT IN (0, 100, 950, 951)))
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_statistic_ext AS s
       WHERE s.stxrelid = c.oid AND s.stxexprs IS NOT NULL)
   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_index AS i
       JOIN pg_catalog.pg_class AS idx ON idx.oid = i.indexrelid
       WHERE i.indrelid = c.oid AND
           (idx.relam <> 403 OR NOT (i.indisvalid AND i.indisready AND i.indislive)
            OR i.indisexclusion OR i.indexprs IS NOT NULL OR i.indpred IS NOT NULL
            OR EXISTS (SELECT 1 FROM pg_catalog.unnest(i.indclass) AS key(opclass)
                LEFT JOIN pg_catalog.pg_opclass AS opc ON opc.oid = key.opclass
                WHERE opc.oid IS NULL OR opc.oid >= 16384
                   OR opc.opcnamespace <> 'pg_catalog'::pg_catalog.regnamespace
                   OR NOT opc.opcdefault)
            OR EXISTS (SELECT 1 FROM pg_catalog.unnest(i.indcollation) AS key(collation_oid)
                WHERE key.collation_oid NOT IN (0, 100, 950, 951))))
FROM pg_catalog.pg_class AS c
WHERE c.oid = $1::bigint::oid AND c.relnamespace = $2::bigint::oid
  AND c.relname::text COLLATE pg_catalog."C" = $4"#;

/// Native access mode for the exclusively leased transaction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Inspect eligibility without permitting DML.
    Preview,
    /// Inspect eligibility and prepare one bounded native DML statement.
    Execute,
}

impl Purpose {
    /// Take fresh catalog snapshots after the schema and table locks are acquired.
    pub(crate) const fn transaction_options(self) -> TransactionOptions {
        TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: matches!(self, Self::Preview),
        }
    }
}

/// PostgreSQL binds a database when connecting and resolves a schema inside it.
struct Target<'a> {
    database: &'a str,
    schema: &'a str,
    table: &'a str,
}

impl<'a> Target<'a> {
    fn new(plan: &'a WritePlan, actual_database: &'a str, schema: &'a str) -> Result<Self> {
        validate_selection(actual_database, Some(schema))?;
        if plan.database != actual_database || !valid_identifier(&plan.table) {
            return Err(invalid(
                "PostgreSQL writes require the current database and a valid table",
            ));
        }
        Ok(Self {
            database: actual_database,
            schema,
            table: &plan.table,
        })
    }

    fn qualified(&self) -> String {
        format!("{}.{}", quote(self.schema), quote(self.table))
    }
}

/// Validate a decoded PostgreSQL database/schema selection before opening a socket.
pub(crate) fn validate_selection(database: &str, schema: Option<&str>) -> Result<()> {
    let schema =
        schema.ok_or_else(|| invalid("PostgreSQL structured writes require an explicit schema"))?;
    if [database, schema].into_iter().any(|name| {
        let lower = name.to_ascii_lowercase();
        !valid_identifier(name)
            || lower.starts_with("pg_")
            || matches!(
                lower.as_str(),
                "information_schema" | "template0" | "template1"
            )
    }) {
        return Err(invalid(
            "PostgreSQL structured writes require a valid user database and schema",
        ));
    }
    Ok(())
}

/// The PostgreSQL namespace identity held by the explicit physical transaction.
#[derive(Clone, Copy)]
pub(crate) struct SchemaOid(i64);

/// Pin and verify the requested namespace before publishing an explicit transaction.
pub(crate) async fn bind_schema(
    handle: &SessionHandle,
    database: &str,
    schema: &str,
    query_id: QueryId,
    deadline: Instant,
) -> Result<SchemaOid> {
    validate_selection(database, Some(schema))?;
    let probe = Probe {
        handle,
        query_id,
        deadline,
    };
    probe.verify_open(database, Purpose::Execute).await?;
    let namespace = probe.pin_schema(schema).await?;
    probe.check_schema(schema, namespace).await?;
    Ok(namespace)
}

/// Scope and, for execution, the statement rendered from the same locked evidence.
pub(crate) struct Inspection {
    pub(crate) scope: WriteScope,
    statement: Option<Statement>,
}

impl Inspection {
    /// Consume the evidence to dispatch DML on the same physical transaction.
    pub(crate) fn into_statement(self) -> Result<(String, Vec<Value>, u64)> {
        let expected = self.scope.allowed_rows()?;
        let statement = self.statement.ok_or_else(unverified)?;
        Ok((statement.sql, statement.params, expected))
    }
}

struct Statement {
    sql: String,
    params: Vec<Value>,
}

/// Inspect an exclusively owned PostgreSQL transaction opened with `Purpose::transaction_options`.
///
/// The outer owner keeps the same session through DML, reauthorization, audit and native
/// settlement. It must cancel or retire the session on interruption, and roll back on every
/// failed inspection or DML. A preview is always rolled back.
pub(crate) async fn inspect(
    handle: &SessionHandle,
    plan: &WritePlan,
    actual_database: &str,
    expected_schema: Option<SchemaOid>,
    purpose: Purpose,
    query_id: QueryId,
    deadline: Instant,
) -> Result<Inspection> {
    let schema = plan
        .schema
        .as_deref()
        .ok_or_else(|| invalid("PostgreSQL structured writes require an explicit schema"))?;
    let target = Target::new(plan, actual_database, schema)?;
    let columns = ReferencedColumns::new(&plan.action)?;
    let probe = Probe {
        handle,
        query_id,
        deadline,
    };
    probe.verify_open(target.database, purpose).await?;
    let namespace = if let Some(expected) = expected_schema {
        probe.check_schema(target.schema, expected).await?;
        expected
    } else {
        probe.pin_schema(target.schema).await?
    };
    let relation = oid(&probe
        .row(
            FIND_TABLE,
            vec![Value::Int(namespace.0), text(target.table)],
        )
        .await?)?;
    let qualified = target.qualified();
    probe
        .command(&lock_sql(&qualified))
        .await
        .map_err(|error| lock_error(error, "postgresql.write_lock_failed"))?;

    match probe
        .row(
            CHECK_TABLE,
            vec![
                Value::Int(relation),
                Value::Int(namespace.0),
                text(columns.privilege),
                text(target.table),
            ],
        )
        .await?
        .as_slice()
    {
        [Value::Bool(true), Value::Bool(true)] => {}
        [Value::Bool(false), Value::Bool(_)] => return Err(denied()),
        _ => return Err(unverified()),
    }

    let metadata = columns.metadata_statement(relation);
    let values = probe.row(&metadata.sql, metadata.params).await?;
    let types = columns.decode_metadata(&values)?;
    let prepared = render(&plan.action, &qualified, &types)?;
    let cap = plan.action.max_rows();
    let scope = if let Some(statement) = prepared.scope_statement(&qualified, cap) {
        scope_from_row(
            &probe.row(&statement.sql, statement.params).await?,
            cap as u64,
        )?
    } else if let WriteAction::Insert(rows) = &plan.action {
        WriteScope::Bounded(rows.len() as u64)
    } else {
        return Err(unverified());
    };

    Ok(Inspection {
        scope,
        statement: (purpose == Purpose::Execute).then_some(prepared.dml),
    })
}

/// Require a completed native statement and the exact count proved by the locked preflight.
/// A failed check must reach the transaction owner before it attempts native commit.
pub(crate) fn verify_dml(start: &ExecutionStart, expected: u64) -> Result<u64> {
    let [statement] = start.statements.as_slice() else {
        return Err(unverified());
    };
    if statement.index != 0 || statement.has_result_set || start.first_batch.is_some() {
        return Err(unverified());
    }
    let affected = statement.rows_affected.ok_or_else(unverified)?;
    if affected != expected {
        return Err(Error::failed_precondition(
            ErrorCode::MCP_INVALID_ARGUMENT,
            "The PostgreSQL affected row count differs from the locked preflight",
        ));
    }
    Ok(affected)
}

fn settings(millis: i32) -> [String; 4] {
    [
        "SET LOCAL search_path TO pg_catalog, pg_temp".to_owned(),
        "SET LOCAL row_security TO on".to_owned(),
        format!("SET LOCAL statement_timeout TO {millis}"),
        format!("SET LOCAL lock_timeout TO {}", millis.min(250)),
    ]
}

fn lock_sql(qualified: &str) -> String {
    // Conflicts with writers, trigger creation, FK changes and concurrent index builds.
    // ONLY avoids acquiring inherited-table locks. Qualification is pinned separately.
    format!("LOCK TABLE ONLY {qualified} IN SHARE ROW EXCLUSIVE MODE NOWAIT")
}

struct Probe<'a> {
    handle: &'a SessionHandle,
    query_id: QueryId,
    deadline: Instant,
}

impl Probe<'_> {
    // Verify the physical database, native mode and dedicated login before admitting a write.
    async fn verify_open(&self, database: &str, purpose: Purpose) -> Result<()> {
        if self.handle.summary().driver_id.as_str() != "postgresql" {
            return Err(unverified());
        }
        let context = self
            .handle
            .session_context()
            .await
            .map_err(|error| sanitized(&error))?;
        if context.catalog_kind != CatalogKind::Database || context.transaction_open != Some(true) {
            return Err(unverified());
        }
        if context.default_catalog.as_deref() != Some(database) {
            return Err(wrong_database());
        }
        for sql in settings(self.remaining_millis()?) {
            self.command(&sql).await?;
        }
        let mode = if purpose == Purpose::Preview {
            "on"
        } else {
            "off"
        };
        match self
            .row(SESSION, vec![text(database), text(mode)])
            .await?
            .as_slice()
        {
            [Value::Bool(true), Value::Bool(true), Value::Bool(true)] => Ok(()),
            [Value::Bool(false), ..] => Err(wrong_database()),
            [Value::Bool(true), Value::Bool(true), Value::Bool(false)] => Err(denied()),
            _ => Err(unverified()),
        }
    }

    async fn pin_schema(&self, schema: &str) -> Result<SchemaOid> {
        let address = self
            .row(PIN_SCHEMA, vec![text(schema)])
            .await
            .map_err(|error| lock_error(error, "postgresql.write_schema_lock_failed"))?;
        oid(&address).map(SchemaOid)
    }

    async fn check_schema(&self, schema: &str, expected: SchemaOid) -> Result<()> {
        let evidence = self.row(CHECK_SCHEMA, vec![text(schema)]).await?;
        match evidence.as_slice() {
            [Value::Int(oid), Value::Bool(allowed), Value::Bool(true)] if *oid == expected.0 => {
                if *allowed {
                    Ok(())
                } else {
                    Err(denied())
                }
            }
            _ => Err(Error::failed_precondition(
                ErrorCode::MCP_INVALID_ARGUMENT,
                "The PostgreSQL schema no longer matches the namespace locked by this transaction",
            )),
        }
    }

    fn remaining_millis(&self) -> Result<i32> {
        Ok(i32::try_from(self.remaining()?.as_millis())
            .unwrap_or(i32::MAX)
            .max(1))
    }

    fn remaining(&self) -> Result<std::time::Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::MCP_QUERY_TIMEOUT,
                    ErrorCategory::Timeout,
                    "The PostgreSQL write preflight timed out",
                )
            })
    }

    async fn run(&self, sql: &str, params: Vec<Value>) -> Result<ExecutionStart> {
        self.handle
            .execute_parameterized(ParameterizedExecuteRequest {
                query_id: self.query_id,
                sql: sql.to_owned(),
                params,
                max_rows: Some(1),
                timeout: Some(self.remaining()?),
            })
            .await
            .map_err(|error| sanitized(&error))
    }

    async fn command(&self, sql: &str) -> Result<()> {
        let start = self.run(sql, Vec::new()).await?;
        if matches!(start.statements.as_slice(), [s] if s.index == 0 && !s.has_result_set)
            && start.first_batch.is_none()
        {
            Ok(())
        } else {
            let _ = self.handle.close_query(&self.query_id).await;
            Err(unverified())
        }
    }

    async fn row(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Value>> {
        let start = self.run(sql, params).await?;
        if let Some(row) = single_row(&start) {
            Ok(row.iter().map(|cell| cell.value.clone()).collect())
        } else {
            let _ = self.handle.close_query(&self.query_id).await;
            Err(unverified())
        }
    }
}

fn single_row(start: &ExecutionStart) -> Option<&[Cell]> {
    let [statement] = start.statements.as_slice() else {
        return None;
    };
    let batch = start.first_batch.as_ref()?;
    let [row] = batch.rows.as_slice() else {
        return None;
    };
    (statement.index == 0
        && statement.has_result_set
        && batch.statement_index == 0
        && !batch.has_more
        && batch.next_cursor.is_none()
        && !row.iter().any(|cell| cell.truncated))
    .then_some(row)
}

fn oid(row: &[Value]) -> Result<i64> {
    match row {
        [Value::Int(value)] if *value > 0 && u32::try_from(*value).is_ok() => Ok(*value),
        _ => Err(unverified()),
    }
}

fn scope_from_row(row: &[Value], cap: u64) -> Result<WriteScope> {
    let [Value::Int(count), Value::Bool(has_unmatched)] = row else {
        return Err(unverified());
    };
    let count = u64::try_from(*count).map_err(|_| unverified())?;
    match count {
        n if n == cap + 1 => Ok(WriteScope::OverLimit(n)),
        n if n > cap => Err(unverified()),
        n if n > 0 && !has_unmatched => Ok(WriteScope::EntireTable(n)),
        n => Ok(WriteScope::Bounded(n)),
    }
}

struct ReferencedColumns<'a> {
    write: BTreeSet<&'a str>,
    read: BTreeSet<&'a str>,
    privilege: &'static str,
}

impl<'a> ReferencedColumns<'a> {
    fn new(action: &'a WriteAction) -> Result<Self> {
        let mut columns = Self {
            write: BTreeSet::new(),
            read: BTreeSet::new(),
            privilege: match action {
                WriteAction::Insert(_) => "INSERT",
                WriteAction::Update { .. } => "UPDATE",
                WriteAction::Delete(_) => "DELETE",
            },
        };
        let mut add_changes = |changes: &'a [sqarvo_driver_api::ColumnChange]| -> Result<()> {
            if changes.is_empty()
                || changes.len() > 64
                || !changes.iter().all(|change| {
                    valid_identifier(&change.column) && columns.write.insert(change.column.as_str())
                })
            {
                return Err(invalid("The PostgreSQL write has invalid columns"));
            }
            Ok(())
        };
        let filter = match action {
            WriteAction::Insert(rows) => {
                let first = rows
                    .first()
                    .filter(|_| rows.len() <= action.max_rows())
                    .ok_or_else(|| invalid("The PostgreSQL insert row count is out of range"))?;
                add_changes(&first.values)?;
                if rows.iter().any(|row| {
                    row.values.len() != first.values.len()
                        || row
                            .values
                            .iter()
                            .zip(&first.values)
                            .any(|(a, b)| a.column != b.column)
                }) {
                    return Err(invalid(
                        "The PostgreSQL insert rows must have identical columns",
                    ));
                }
                None
            }
            WriteAction::Update { changes, filter } => {
                add_changes(changes)?;
                Some(filter)
            }
            WriteAction::Delete(filter) => Some(filter),
        };
        if let Some(filter) = filter {
            if filter.conditions.is_empty() || filter.conditions.len() > 32 {
                return Err(invalid(
                    "The PostgreSQL write requires a bounded nonempty filter",
                ));
            }
            for condition in &filter.conditions {
                if !valid_identifier(&condition.column) {
                    return Err(invalid("The PostgreSQL filter has an invalid column"));
                }
                columns.read.insert(&condition.column);
            }
        }
        Ok(columns)
    }

    fn metadata_statement(&self, relation: i64) -> Statement {
        let mut params = vec![Value::Int(relation), text(self.privilege)];
        let required = self
            .write
            .union(&self.read)
            .map(|column| {
                let index = params.len() + 1;
                params.push(text(column));
                format!(
                    "(${index}::text, {}, {})",
                    self.write.contains(column),
                    self.read.contains(column)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        Statement {
            sql: format!(
                r#"
                SELECT pg_catalog.count(a.attnum)::bigint,
                  COALESCE(pg_catalog.bool_and(
                    (NOT needed.writable OR pg_catalog.has_column_privilege(a.attrelid, a.attnum, $2))
                    AND (NOT needed.readable OR pg_catalog.has_column_privilege(a.attrelid, a.attnum, 'SELECT'))
                  ), false),
                  pg_catalog.json_object_agg(needed.name, a.atttypid::bigint)::text
                FROM (VALUES {required}) AS needed(name, writable, readable)
                LEFT JOIN pg_catalog.pg_attribute AS a ON a.attrelid = $1::bigint::oid
                  AND a.attname::text COLLATE pg_catalog."C" = needed.name
                  AND a.attnum > 0 AND NOT a.attisdropped"#
            ),
            params,
        }
    }

    fn decode_metadata(&self, values: &[Value]) -> Result<BTreeMap<String, u32>> {
        let [Value::Int(count), Value::Bool(allowed), Value::Text(types)] = values else {
            return Err(unverified());
        };
        let expected = self.write.union(&self.read).count();
        if usize::try_from(*count).ok() != Some(expected) {
            return Err(invalid("A PostgreSQL write column does not exist"));
        }
        if !allowed {
            return Err(denied());
        }
        let columns: BTreeMap<String, u32> =
            serde_json::from_str(types).map_err(|_| unverified())?;
        if columns.len() != expected
            || self
                .write
                .union(&self.read)
                .any(|name| !columns.contains_key(*name))
        {
            return Err(unverified());
        }
        Ok(columns)
    }
}

struct Rendered {
    dml: Statement,
    predicate: Option<Statement>,
}

impl Rendered {
    fn scope_statement(&self, qualified: &str, cap: usize) -> Option<Statement> {
        let Statement {
            sql: predicate,
            params,
        } = self.predicate.as_ref()?;
        let limit = cap + 1;
        let sql = format!(
            "SELECT matched, CASE WHEN matched BETWEEN 1 AND {cap} THEN \
               EXISTS (SELECT 1 FROM ONLY {qualified} WHERE ({predicate}) IS NOT TRUE) \
               ELSE true END \
             FROM (SELECT pg_catalog.count(*) AS matched FROM \
                  (SELECT 1 FROM ONLY {qualified} WHERE {predicate} LIMIT {limit}) AS bounded) AS counts"
        );
        Some(Statement {
            sql,
            params: params.clone(),
        })
    }
}

fn render(
    action: &WriteAction,
    qualified: &str,
    types: &BTreeMap<String, u32>,
) -> Result<Rendered> {
    let mut params = Vec::new();
    let mut scope = None;
    let mut predicate_for = |filter: &Filter, params: &mut Vec<Value>| -> Result<String> {
        let mut scope_params = Vec::new();
        scope = Some(Statement {
            sql: predicate(filter, types, &mut scope_params)?,
            params: scope_params,
        });
        predicate(filter, types, params)
    };
    let sql = match action {
        WriteAction::Insert(rows) => {
            let first = rows.first().ok_or_else(unverified)?;
            let names = first
                .values
                .iter()
                .map(|change| quote(&change.column))
                .collect::<Vec<_>>()
                .join(", ");
            let tuples = rows
                .iter()
                .map(|row| {
                    let values = row
                        .values
                        .iter()
                        .map(|change| parameter(types, &change.column, &change.value, &mut params))
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    Ok(format!("({values})"))
                })
                .collect::<Result<Vec<_>>>()?
                .join(", ");
            format!("INSERT INTO {qualified} ({names}) VALUES {tuples}")
        }
        WriteAction::Update { changes, filter } => {
            let assignments = changes
                .iter()
                .map(|change| {
                    let value = parameter(types, &change.column, &change.value, &mut params)?;
                    Ok(format!("{} = {value}", quote(&change.column)))
                })
                .collect::<Result<Vec<_>>>()?
                .join(", ");
            let predicate = predicate_for(filter, &mut params)?;
            format!("UPDATE ONLY {qualified} SET {assignments} WHERE {predicate}")
        }
        WriteAction::Delete(filter) => {
            let predicate = predicate_for(filter, &mut params)?;
            format!("DELETE FROM ONLY {qualified} WHERE {predicate}")
        }
    };
    Ok(Rendered {
        dml: Statement { sql, params },
        predicate: scope,
    })
}

fn predicate(
    filter: &Filter,
    types: &BTreeMap<String, u32>,
    params: &mut Vec<Value>,
) -> Result<String> {
    filter
        .conditions
        .iter()
        .map(|condition| {
            let column = quote(&condition.column);
            let operation = match (condition.operator, &condition.value) {
                (FilterOperator::IsNull, None) => return Ok(format!("{column} IS NULL")),
                (FilterOperator::IsNotNull, None) => return Ok(format!("{column} IS NOT NULL")),
                (FilterOperator::Eq, Some(value)) => ("=", value),
                (FilterOperator::Lt, Some(value)) => ("<", value),
                (FilterOperator::Le, Some(value)) => ("<=", value),
                (FilterOperator::Gt, Some(value)) => (">", value),
                (FilterOperator::Ge, Some(value)) => (">=", value),
                _ => return Err(invalid("The PostgreSQL write has an unsupported filter")),
            };
            let (operator, value) = operation;
            if *value == Value::Null {
                return Err(invalid("PostgreSQL comparisons require a non-null value"));
            }
            let bind = parameter(types, &condition.column, value, params)?;
            Ok(format!("{column} OPERATOR(pg_catalog.{operator}) {bind}"))
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join(" AND "))
}

fn parameter(
    types: &BTreeMap<String, u32>,
    column: &str,
    value: &Value,
    params: &mut Vec<Value>,
) -> Result<String> {
    let ty = match types.get(column) {
        Some(16) => "bool",
        Some(20) => "int8",
        Some(21) => "int2",
        Some(23) => "int4",
        Some(25 | 1043) => "text",
        Some(700) => "float4",
        Some(701) => "float8",
        Some(1700) => "numeric",
        Some(2950) => "uuid",
        _ => return Err(unverified()),
    };
    let mismatch =
        || invalid("A PostgreSQL write value does not match the verified column type or range");
    let bound = match (ty, value) {
        (_, Value::Null)
        | ("bool", Value::Bool(_))
        | ("uuid", Value::Uuid(_))
        | ("numeric", Value::Decimal(_)) => value.clone(),
        ("text", Value::Text(value)) if !value.contains('\0') => Value::Text(value.clone()),
        ("uuid", Value::Text(value)) => {
            Value::Uuid(uuid::Uuid::parse_str(value).map_err(|_| mismatch())?)
        }
        ("int2" | "int4" | "int8", Value::Int(_) | Value::UInt(_)) => {
            let integer = match value {
                Value::Int(value) => *value,
                Value::UInt(value) => i64::try_from(*value).map_err(|_| mismatch())?,
                _ => return Err(mismatch()),
            };
            if (ty == "int2" && i16::try_from(integer).is_err())
                || (ty == "int4" && i32::try_from(integer).is_err())
            {
                return Err(mismatch());
            }
            Value::Int(integer)
        }
        ("float4" | "float8", Value::Float(value)) if value.is_finite() => {
            #[allow(clippy::cast_possible_truncation)]
            let exact = f64::from(*value as f32).to_bits() == value.to_bits();
            if ty == "float4" && !exact {
                return Err(mismatch());
            }
            Value::Float(*value)
        }
        ("numeric", Value::Int(value)) => {
            Value::Decimal(Decimal::new(value.to_string(), 0).map_err(|_| mismatch())?)
        }
        ("numeric", Value::UInt(value)) => {
            Value::Decimal(Decimal::new(value.to_string(), 0).map_err(|_| mismatch())?)
        }
        _ => return Err(mismatch()),
    };
    params.push(bound);
    Ok(format!("${}::pg_catalog.{ty}", params.len()))
}

fn valid_identifier(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 63 && !name.chars().any(char::is_control)
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

fn denied() -> Error {
    Error::new(
        ErrorCode::MCP_CONNECTION_DENIED,
        ErrorCategory::PermissionDenied,
        "PostgreSQL controlled writes require a dedicated login and the target schema and table grants",
    )
}

fn lock_error(error: Error, code: &'static str) -> Error {
    if matches!(
        error.code().as_str(),
        "postgresql.statement_failed" | "postgresql.lock_unavailable"
    ) {
        Error::new(
            ErrorCode::from_static(code),
            error.category(),
            "PostgreSQL could not acquire the write lock",
        )
    } else {
        error
    }
}

fn sanitized(error: &Error) -> Error {
    Error::new(
        error.code(),
        error.category(),
        "PostgreSQL could not complete the native write preflight",
    )
}

fn invalid(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::MCP_INVALID_ARGUMENT, message)
}

fn wrong_database() -> Error {
    Error::failed_precondition(
        ErrorCode::MCP_INVALID_ARGUMENT,
        "The PostgreSQL physical database differs from the requested database",
    )
}

fn unverified() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The PostgreSQL session or target does not meet controlled write requirements",
    )
}

#[cfg(test)]
#[path = "postgresql_write/tests.rs"]
mod tests;
