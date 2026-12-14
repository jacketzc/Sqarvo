//! Structured row writes on the session's blocking ODBC worker.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use odbc_api::handles::Connection;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result, SessionId};
use sqarvo_driver_api::table_data::{classify_rows_affected, invalid_change};
use sqarvo_driver_api::{
    Cell, ChangeOutcome, ColumnChange, InsertOutcome, InsertReport, InsertRowResult,
    InsertRowsRequest, ObjectKind, ObjectRef, PrimaryKey, QueryWriteGuard, Row, RowChange,
    RowChangeCancel, RowChangeReport, RowChangeRequest, RowChangeResult, RowKey, Value,
};

use crate::metadata::{Target, primary_key};
use crate::native::{Operation, StatementHandle, cancelled, connection_lost, limit};
use crate::result::{bind, columns, next_row, row_bytes};
use crate::transaction::TransactionState;
use crate::worker::{
    Worker, as_text, identifier, int, internal_operation, outcome_unknown, unexpected,
};

const STATEMENT_SECONDS: usize = 5;
const BATCH_TIME: Duration = Duration::from_secs(30);
const IMPLICIT_TRANSACTIONS: i64 = 2;
const ANSI_WARNINGS: i64 = 8;
const XACT_ABORT: i64 = 16384;

/// Runs after session admission. `tracked` is the worker's registered native transaction ID.
pub(super) fn apply_row_changes(
    worker: &mut Worker<'_>,
    conn: &Connection<'_>,
    op: &Operation,
    tracked: Option<i64>,
    session: SessionId,
    request: &RowChangeRequest,
    cancel: &RowChangeCancel,
) -> Result<(RowChangeReport, Vec<Option<Row>>)> {
    let target = write_target(session, &request.object)?;
    let changes = request.effective_changes();
    let guard = request.query_guard.as_ref();
    if let Some(guard) = guard {
        guard.validate(changes)?;
    }
    if changes.is_empty() {
        return Err(invalid_change(
            "SQL Server row change batch must not be empty",
        ));
    }
    let mut report = RowChangeReport {
        deferred: request.deferred_changes(),
        ..Default::default()
    };
    if cancel.is_cancelled() {
        report.cancelled = true;
        return Ok((report, Vec::new()));
    }

    in_batch(worker, conn, op, tracked, |worker, batch| {
        let mut renewed = Vec::new();
        let mut return_budget: usize = 2 * 1024 * 1024;
        let table = Table::lock(worker, op, &target)?;
        table.check_guard(&request.object, guard)?;
        if changes
            .iter()
            .any(|change| matches!(change, RowChange::Delete { .. }))
        {
            table.check_delete_permission(worker, op)?;
        }
        table.check_update_permissions(changes)?;
        table.check_inbound_foreign_keys(worker, op, &target)?;
        for (index, change) in changes.iter().enumerate() {
            if cancel.is_cancelled() {
                report.cancelled = true;
                report.executed_changes = report.results.len();
                report.results.clear();
                return Ok(((report, Vec::new()), false));
            }
            batch.check_row(worker)?;
            let originals = guard.map_or(&[][..], |guard| guard.originals[index].as_slice());
            let (outcome, row) = table.change_one(worker, batch, change, originals)?;
            let row = row.filter(|row| match return_budget.checked_sub(row_bytes(row)) {
                Some(available) => {
                    return_budget = available;
                    true
                }
                None => false,
            });
            renewed.push(row);
            report.results.push(RowChangeResult { index, outcome });
        }
        table.recheck(worker, op, &target)?;
        Ok(((report, renewed), true))
    })
}

/// Inserts an ordered batch and returns complete keys from the native OUTPUT rowsets.
pub(super) fn insert_rows(
    worker: &mut Worker<'_>,
    conn: &Connection<'_>,
    op: &Operation,
    tracked: Option<i64>,
    session: SessionId,
    request: &InsertRowsRequest,
) -> Result<InsertReport> {
    let target = write_target(session, &request.object)?;
    let rows = request.effective_rows();
    if rows.is_empty() {
        return Err(invalid_change("SQL Server insert batch must not be empty"));
    }

    in_batch(worker, conn, op, tracked, |worker, batch| {
        let table = Table::lock(worker, op, &target)?;
        table.check_guard(&request.object, request.query_guard.as_ref())?;
        let mut report = InsertReport {
            deferred: request.deferred_rows(),
            ..Default::default()
        };
        for (index, row) in rows.iter().enumerate() {
            batch.check_row(worker)?;
            if let Some(guard) = &request.query_guard {
                guard.validate_columns(&row.values)?;
            }
            let row = match table.insert_one(batch, &row.values) {
                Ok(key) => InsertRowResult {
                    index,
                    outcome: InsertOutcome::Inserted { rows_affected: 1 },
                    key: Some(key),
                    message: None,
                },
                Err(error) if is_row_rejection(&error) => InsertRowResult {
                    index,
                    outcome: InsertOutcome::Failed { code: error.code() },
                    key: None,
                    message: Some(error.message().to_owned()),
                },
                Err(error) => return Err(error),
            };
            report.results.push(row);
        }
        table.recheck(worker, op, &target)?;
        let commit = !report.has_failures();
        report.rolled_back = !commit;
        if !commit {
            for row in &mut report.results {
                row.key = None;
            }
        }
        Ok((report, commit))
    })
}

fn write_target(session: SessionId, object: &ObjectRef) -> Result<Target> {
    if object.kind != ObjectKind::Table {
        return Err(read_only(
            "SQL Server structured writes require a real table",
        ));
    }
    let target = Target::new(session, object)?;
    if target.catalog.is_none() {
        return Err(invalid_change(
            "SQL Server row writes require a database and schema",
        ));
    }
    Ok(target)
}

pub(super) fn browse_edit_version(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
) -> Result<Option<String>> {
    if target.catalog.is_none() {
        return Ok(None);
    }
    let identity = match TableIdentity::read(worker, op, target) {
        Ok(identity) => identity,
        Err(error)
            if error.code() == ErrorCode::TABLE_DATA_READ_ONLY
                || error.code() == ErrorCode::TABLE_DATA_NO_PRIMARY_KEY =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let table = target.qualified_sql()?;
    let sys = target.sys()?;
    let sql = format!(
        "SELECT CAST(CASE WHEN @@TEXTSIZE IN (-1, 2147483647)
             AND NOT EXISTS (SELECT 1 FROM {sys}.masked_columns WHERE object_id = ? AND is_masked = 1)
             AND (HAS_PERMS_BY_NAME(?, N'OBJECT', N'INSERT') = 1
               OR (? = 1 AND (HAS_PERMS_BY_NAME(?, N'OBJECT', N'DELETE') = 1
               OR EXISTS (
                   SELECT 1 FROM {sys}.columns
                   WHERE object_id = ? AND is_identity = 0 AND is_computed = 0
                     AND is_hidden = 0 AND generated_always_type = 0 AND system_type_id <> 189
                     AND HAS_PERMS_BY_NAME(?, N'OBJECT', N'UPDATE', name, N'COLUMN') = 1))))
             THEN 1 ELSE 0 END AS int)"
    );
    let params = vec![
        Value::Int(identity.id),
        Value::Text(table.clone()),
        Value::Int(i64::from(no_inbound_foreign_keys(
            worker,
            op,
            target,
            identity.id,
        )?)),
        Value::Text(table.clone()),
        Value::Int(identity.id),
        Value::Text(table),
    ];
    let rows = worker.read_internal(op, &sql, params, 1)?;
    match rows.as_slice() {
        [row] if row.len() == 1 => Ok((int(&row[0].value)? == 1).then_some(identity.version)),
        _ => Err(unexpected()),
    }
}

fn no_inbound_foreign_keys(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
    id: i64,
) -> Result<bool> {
    // Ask for the parent property because catalog rows for referencing tables can be hidden.
    let sys = target.sys()?;
    let database = target.catalog.as_ref().ok_or_else(unexpected)?;
    let sql = format!(
        "EXEC {sys}.sp_executesql
            N'SELECT CASE WHEN DB_ID()=DB_ID(@database)
                THEN OBJECTPROPERTY(@object_id,N''TableHasForeignRef'') END',
            N'@database sysname, @object_id int', ?, ?"
    );
    let params = vec![Value::Text(database.clone()), Value::Int(id)];
    let rows = worker.read_internal(op, &sql, params, 1)?;
    Ok(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [cell] if cell.value == Value::Int(0))),
    )
}

/// Catalog evidence for the table shape. Writes reacquire and recheck it under lock.
#[derive(PartialEq, Eq)]
pub(super) struct TableIdentity {
    id: i64,
    /// The version stored in a driver-issued write guard.
    pub version: String,
    key_len: usize,
}

impl TableIdentity {
    /// Read eligibility and identity from the target database's catalog.
    pub fn read(worker: &Worker<'_>, op: &Operation, target: &Target) -> Result<Self> {
        if target.catalog.is_none() {
            return Err(invalid_change(
                "SQL Server row writes require a database and schema",
            ));
        }
        let id = target.id(worker, op)?;
        let sys = target.sys()?;
        let sql = format!(
            "SELECT s.name, t.name, CONVERT(nvarchar(23),t.create_date,121),
                    CONVERT(nvarchar(23),t.modify_date,121),
                    (SELECT COUNT(*) FROM {sys}.indexes i
                     JOIN {sys}.index_columns k ON k.object_id=i.object_id AND k.index_id=i.index_id
                     WHERE i.object_id=t.object_id AND i.is_primary_key=1
                       AND i.is_disabled=0 AND k.key_ordinal>0)
             FROM {sys}.tables t JOIN {sys}.schemas s ON s.schema_id=t.schema_id
             WHERE t.object_id=? AND t.is_ms_shipped=0 AND t.is_external=0
               AND t.is_memory_optimized=0 AND t.temporal_type<>1
               AND NOT EXISTS (SELECT 1 FROM {sys}.columns c
                               WHERE c.object_id=t.object_id AND c.is_hidden=1)
               AND NOT EXISTS (SELECT 1 FROM {sys}.triggers tr
                               WHERE tr.parent_id=t.object_id AND tr.is_disabled=0)"
        );
        let rows = worker.read_internal(op, &sql, vec![Value::Int(id)], 1)?;
        let [row] = rows.as_slice() else {
            return Err(read_only(
                "SQL Server table kind does not support structured writes",
            ));
        };
        let [schema, name, created, modified, keys] = row.as_slice() else {
            return Err(unexpected());
        };
        if as_text(&schema.value)? != target.schema || as_text(&name.value)? != target.name {
            return Err(stale_target());
        }
        let key_len = usize::try_from(int(&keys.value)?).map_err(|_| unexpected())?;
        if key_len == 0 {
            return Err(Error::failed_precondition(
                ErrorCode::TABLE_DATA_NO_PRIMARY_KEY,
                "SQL Server structured writes require an enabled primary key",
            ));
        }
        Ok(Self {
            id,
            version: format!(
                "{id}:{}:{}",
                as_text(&created.value)?,
                as_text(&modified.value)?
            ),
            key_len,
        })
    }
}

#[derive(PartialEq, Eq)]
enum ColumnWrite {
    Generated,
    Required,
    Optional,
}

struct WriteColumn {
    name: String,
    sql: String,
    write: ColumnWrite,
    masked: bool,
    computed: bool,
    can_update: bool,
}

struct Table {
    sql: String,
    identity: TableIdentity,
    key: PrimaryKey,
    columns: Vec<WriteColumn>,
}

impl Table {
    fn lock(worker: &Worker<'_>, op: &Operation, target: &Target) -> Result<Self> {
        let identity = TableIdentity::read(worker, op, target)?;
        let sql = target.qualified_sql()?;
        // Hold a lock even for an empty target. This serializes structured writes and
        // excludes table definition changes until the batch settles.
        worker.read_internal(
            op,
            &format!("SELECT TOP (1) 1 FROM {sql} WITH (TABLOCKX, HOLDLOCK)"),
            vec![],
            1,
        )?;
        if TableIdentity::read(worker, op, target)? != identity {
            return Err(stale_target());
        }
        let key = primary_key(worker, op, target, identity.id)?;
        if key.len() != identity.key_len
            || !(1_u32..)
                .zip(&key.columns)
                .all(|(index, column)| index == column.position)
        {
            return Err(stale_target());
        }
        let sys = target.sys()?;
        let query = format!(
            "SELECT name,
                    CASE WHEN is_identity=1 OR is_computed=1 OR is_hidden=1
                           OR generated_always_type<>0 OR system_type_id=189 THEN 0
                         WHEN is_nullable=0 AND default_object_id=0 THEN 1
                         ELSE 2 END,
                    CONVERT(int,is_masked), CONVERT(int,is_computed),
                    HAS_PERMS_BY_NAME(?, N'OBJECT', N'UPDATE', name, N'COLUMN'),
                    COUNT(*) OVER ()
             FROM {sys}.columns WHERE object_id=? ORDER BY column_id"
        );
        let params = vec![Value::Text(sql.clone()), Value::Int(identity.id)];
        let rows = worker.read_internal(op, &query, params, 256)?;
        let columns = rows
            .iter()
            .map(|row| {
                let [name, write, masked, computed, update, total] = row.as_slice() else {
                    return Err(unexpected());
                };
                if usize::try_from(int(&total.value)?).ok() != Some(rows.len()) {
                    return Err(stale_target());
                }
                let name = as_text(&name.value)?.to_owned();
                let write = match int(&write.value)? {
                    0 => ColumnWrite::Generated,
                    1 => ColumnWrite::Required,
                    2 => ColumnWrite::Optional,
                    _ => return Err(unexpected()),
                };
                Ok(WriteColumn {
                    sql: identifier(&name)?,
                    name,
                    write,
                    masked: int(&masked.value)? == 1,
                    computed: int(&computed.value)? == 1,
                    can_update: update.value == Value::Int(1),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let table = Self {
            sql,
            identity,
            key,
            columns,
        };
        for column in &table.key.columns {
            table.column(&column.name)?;
        }
        Ok(table)
    }

    fn check_delete_permission(&self, worker: &Worker<'_>, op: &Operation) -> Result<()> {
        let sql = "SELECT HAS_PERMS_BY_NAME(?, N'OBJECT', N'DELETE')";
        let rows = worker.read_internal(op, sql, vec![Value::Text(self.sql.clone())], 1)?;
        match rows.as_slice() {
            [row] if matches!(row.as_slice(), [cell] if cell.value == Value::Int(1)) => Ok(()),
            _ => Err(permission_denied()),
        }
    }

    fn check_update_permissions(&self, changes: &[RowChange]) -> Result<()> {
        for change in changes {
            if let RowChange::Update { changes, .. } = change {
                for change in changes {
                    if !self.column(&change.column)?.can_update {
                        return Err(permission_denied());
                    }
                }
            }
        }
        Ok(())
    }

    fn check_inbound_foreign_keys(
        &self,
        worker: &Worker<'_>,
        op: &Operation,
        target: &Target,
    ) -> Result<()> {
        // A cascade can run a child table trigger and invalidate the outer savepoint.
        // Ask for the parent property because catalog rows for children can be hidden.
        // Evaluate it in the verified database while holding the batch's table lock.
        if no_inbound_foreign_keys(worker, op, target, self.identity.id)? {
            Ok(())
        } else {
            Err(read_only(
                "SQL Server row changes require a verified absence of referencing foreign keys",
            ))
        }
    }

    fn recheck(&self, worker: &Worker<'_>, op: &Operation, target: &Target) -> Result<()> {
        if TableIdentity::read(worker, op, target)? != self.identity {
            return Err(stale_target());
        }
        Ok(())
    }

    fn check_guard(&self, object: &ObjectRef, guard: Option<&QueryWriteGuard>) -> Result<()> {
        if let Some(guard) = guard
            && (&guard.target.object != object
                || guard.target.primary_key != self.key
                || guard.target.version != self.identity.version
                || !guard
                    .target
                    .columns
                    .iter()
                    .all(|column| self.column(&column.name).is_ok())
                || (guard.target.can_delete && guard.target.columns.len() != self.columns.len()))
        {
            return Err(stale_target());
        }
        Ok(())
    }

    fn column(&self, name: &str) -> Result<&WriteColumn> {
        self.columns
            .iter()
            .find(|column| column.name == name)
            .ok_or_else(|| invalid_change("SQL Server column is outside the verified table"))
    }

    fn observable_column(&self, name: &str) -> Result<&WriteColumn> {
        let column = self.column(name)?;
        // A computed column can inherit masking from another column on its table.
        if column.masked || (column.computed && self.columns.iter().any(|column| column.masked)) {
            return Err(read_only(
                "SQL Server cannot verify a dynamically masked row value",
            ));
        }
        Ok(column)
    }

    fn write_columns(&self, values: &[ColumnChange]) -> Result<Vec<&WriteColumn>> {
        let mut seen = BTreeSet::new();
        values
            .iter()
            .map(|value| {
                if !seen.insert(&value.column) || !comparable(&value.value) {
                    return Err(invalid_change(
                        "Duplicate column or unsupported SQL Server value",
                    ));
                }
                let column = self.column(&value.column)?;
                if column.write == ColumnWrite::Generated {
                    return Err(Error::failed_precondition(
                        ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE,
                        "SQL Server will generate this column's value",
                    ));
                }
                Ok(column)
            })
            .collect()
    }

    fn key_columns(&self) -> Result<Vec<&str>> {
        self.key
            .columns
            .iter()
            .map(|column| Ok(self.observable_column(&column.name)?.sql.as_str()))
            .collect()
    }

    fn insert_one(&self, batch: &Batch<'_, '_>, values: &[ColumnChange]) -> Result<RowKey> {
        let columns = self.write_columns(values)?;
        let keys = self.key_columns()?;
        let output = keys
            .iter()
            .map(|key| format!("INSERTED.{key}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = if columns.is_empty() {
            format!("INSERT INTO {} OUTPUT {output} DEFAULT VALUES", self.sql)
        } else {
            let names = columns
                .iter()
                .map(|column| column.sql.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let markers = vec!["?"; columns.len()].join(", ");
            format!(
                "INSERT INTO {} ({names}) OUTPUT {output} VALUES ({markers})",
                self.sql
            )
        };
        let params = values.iter().map(|value| value.value.clone()).collect();
        let row = batch.output(&sql, params).map_err(|error| {
            if error.code() == ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION
                && self.columns.iter().any(|column| {
                    column.write == ColumnWrite::Required
                        && !columns.iter().any(|given| given.name == column.name)
                })
            {
                Error::failed_precondition(
                    ErrorCode::TABLE_DATA_NOT_NULL_WITHOUT_DEFAULT,
                    "A required SQL Server column has no default value",
                )
            } else {
                error
            }
        })?;
        let row = row.ok_or_else(|| {
            Error::already_exists(
                ErrorCode::TABLE_DATA_UNIQUE_VIOLATION,
                "SQL Server did not insert a row into a unique key",
            )
        })?;
        if row.len() != self.key.len()
            || row
                .iter()
                .any(|cell| cell.truncated || cell.is_null() || !comparable(&cell.value))
        {
            return Err(read_only(
                "SQL Server could not return a complete native inserted key",
            ));
        }
        Ok(RowKey::new(
            row.into_iter().map(|cell| cell.value).collect(),
        ))
    }

    fn change_one(
        &self,
        worker: &Worker<'_>,
        batch: &Batch<'_, '_>,
        change: &RowChange,
        originals: &[ColumnChange],
    ) -> Result<(ChangeOutcome, Option<Row>)> {
        let key = change.key();
        if !key.matches(&self.key)
            || key
                .values
                .iter()
                .any(|value| value.is_null() || !comparable(value))
        {
            return Err(invalid_change(
                "SQL Server writes require a complete native primary key",
            ));
        }
        let keys = self.key_columns()?;
        let predicate = keys
            .iter()
            .map(|key| format!("{key} = ?"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let mut projection = keys.clone();
        let mut seen = BTreeSet::new();
        let mut original_positions = Vec::new();
        for original in originals {
            if !seen.insert(&original.column) || !comparable(&original.value) {
                return Err(invalid_change(
                    "Original SQL Server values must be complete and lossless",
                ));
            }
            let column = self.observable_column(&original.column)?.sql.as_str();
            let position = projection.iter().position(|key| *key == column);
            original_positions.push(position.unwrap_or(projection.len()));
            if position.is_none() {
                projection.push(column);
            }
        }
        let comparison = format!(
            "SELECT {} FROM {} WHERE {predicate}",
            projection.join(", "),
            self.sql
        );
        let expected = change.effective_expected_rows();
        let rows = worker.read_internal(batch.op, &comparison, key.values.clone(), 1)?;
        let Some(row) = rows.first() else {
            return Ok((ChangeOutcome::RowNotFound, None));
        };
        if row.len() != projection.len() {
            return Err(unexpected());
        }
        if !row
            .iter()
            .zip(&key.values)
            .all(|(cell, expected)| identical(cell, expected))
            || !original_positions
                .iter()
                .zip(originals)
                .all(|(&position, original)| identical(&row[position], &original.value))
        {
            return Ok((
                ChangeOutcome::Conflict {
                    expected,
                    actual: 0,
                },
                None,
            ));
        }
        let capture = matches!(change, RowChange::Update { .. }) && !original_positions.is_empty();
        let output_key = capture.then(|| {
            keys.iter()
                .map(|key| format!("INSERTED.{key}"))
                .collect::<Vec<_>>()
                .join(", ")
        });
        let (sql, mut params) =
            self.change_statement(change, &predicate, output_key.as_deref().unwrap_or("1"))?;
        params.extend_from_slice(&key.values);
        let Some(returned) = batch.output(&sql, params)? else {
            return Ok((classify_rows_affected(expected, 0), None));
        };
        // Only the physical primary key goes into OUTPUT. The native key also
        // covers server-side value conversion and persisted computed keys.
        let renewed = if capture {
            self.read_updated_row(
                worker,
                batch.op,
                &predicate,
                &projection,
                &original_positions,
                &returned,
            )?
        } else {
            if !matches!(returned.as_slice(), [cell] if cell.value == Value::Int(1)) {
                return Err(unexpected());
            }
            None
        };
        Ok((classify_rows_affected(expected, 1), renewed))
    }

    fn read_updated_row(
        &self,
        worker: &Worker<'_>,
        op: &Operation,
        predicate: &str,
        projection: &[&str],
        original_positions: &[usize],
        returned: &[Cell],
    ) -> Result<Option<Row>> {
        if returned.len() != self.key.len()
            || returned
                .iter()
                .any(|cell| cell.truncated || cell.is_null() || !comparable(&cell.value))
        {
            return Err(read_only(
                "SQL Server could not return a complete updated key",
            ));
        }
        let new_key = returned.iter().map(|cell| cell.value.clone()).collect();
        let original_columns = original_positions
            .iter()
            .map(|&position| projection[position])
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {original_columns} FROM {} WHERE {predicate}",
            self.sql
        );
        Ok(worker
            .read_internal(op, &sql, new_key, 1)?
            .pop()
            .filter(|row| {
                row.len() == original_positions.len()
                    && row
                        .iter()
                        .all(|cell| !cell.truncated && comparable(&cell.value))
                    && returned.iter().enumerate().all(|(key_position, returned)| {
                        original_positions
                            .iter()
                            .position(|&position| position == key_position)
                            .is_some_and(|position| identical(&row[position], &returned.value))
                    })
            }))
    }

    fn change_statement(
        &self,
        change: &RowChange,
        predicate: &str,
        output: &str,
    ) -> Result<(String, Vec<Value>)> {
        Ok(match change {
            RowChange::Update { changes, .. } => {
                if changes.is_empty() {
                    return Err(invalid_change(
                        "SQL Server row update must specify a column",
                    ));
                }
                let columns = self.write_columns(changes)?;
                let assignments = columns
                    .iter()
                    .map(|column| format!("{} = ?", column.sql))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    format!(
                        "UPDATE {} SET {assignments} OUTPUT {output} WHERE {predicate}",
                        self.sql
                    ),
                    changes
                        .iter()
                        .map(|value| value.value.clone())
                        .collect::<Vec<_>>(),
                )
            }
            RowChange::Delete { .. } => (
                format!("DELETE FROM {} OUTPUT 1 WHERE {predicate}", self.sql),
                vec![],
            ),
        })
    }
}

fn comparable(value: &Value) -> bool {
    match value {
        Value::Unsupported { .. } | Value::Array(_) => false,
        Value::Float(value) => value.is_finite(),
        _ => true,
    }
}

fn identical(cell: &Cell, expected: &Value) -> bool {
    !cell.truncated
        && comparable(&cell.value)
        && match (&cell.value, expected) {
            (Value::Float(actual), Value::Float(expected)) => {
                actual.to_bits() == expected.to_bits()
            }
            (Value::Timestamp(actual), Value::Timestamp(expected)) => {
                actual == expected && actual.offset() == expected.offset()
            }
            (Value::Int(signed), Value::UInt(unsigned))
            | (Value::UInt(unsigned), Value::Int(signed)) => {
                u64::try_from(*signed).ok() == Some(*unsigned)
            }
            (actual, expected) => actual == expected,
        }
}

fn is_row_rejection(error: &Error) -> bool {
    matches!(
        error.code(),
        ErrorCode::CONFIG_INVALID
            | ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE
            | ErrorCode::TABLE_DATA_UNIQUE_VIOLATION
            | ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION
            | ErrorCode::TABLE_DATA_NOT_NULL_WITHOUT_DEFAULT
    ) || (error.code().as_str() == "sqlserver.statement_failed"
        && matches!(
            error.category(),
            ErrorCategory::InvalidArgument | ErrorCategory::FailedPrecondition
        ))
}

fn read_only(message: &'static str) -> Error {
    Error::failed_precondition(ErrorCode::TABLE_DATA_READ_ONLY, message)
}

fn stale_target() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_STALE,
        "SQL Server table or primary key changed",
    )
}

fn transaction_failed() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_FAILED,
        "SQL Server row write transaction changed or cannot be committed",
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Observation {
    state: TransactionState,
    id: Option<i64>,
}

struct WriteSettings {
    options: i64,
    text_size: i64,
}

impl WriteSettings {
    fn validate(&self) -> Result<()> {
        // ANSI_WARNINGS prevents silent truncation. XACT_ABORT would doom an outer transaction
        // after a row error and make its batch savepoint unusable.
        if self.options & (IMPLICIT_TRANSACTIONS | XACT_ABORT) != 0
            || self.options & ANSI_WARNINGS == 0
        {
            return Err(read_only(
                "SQL Server row writes require IMPLICIT_TRANSACTIONS and XACT_ABORT OFF, and ANSI_WARNINGS ON",
            ));
        }
        // A finite limit below the maximum SQL Server LOB size can cut values before ODBC
        // sees them. ODBC's truncation indicator only describes the bytes the server sent.
        if self.text_size != -1 && self.text_size != i64::from(i32::MAX) {
            return Err(read_only(
                "SQL Server row writes require TEXTSIZE -1 or 2147483647 to verify complete values",
            ));
        }
        Ok(())
    }
}

fn observe(worker: &Worker<'_>, op: &Operation) -> Result<(Observation, WriteSettings)> {
    let rows = worker.read_internal(
        op,
        "SELECT XACT_STATE(), @@TRANCOUNT,
                CASE WHEN @@TRANCOUNT>0 THEN CURRENT_TRANSACTION_ID() END, @@OPTIONS, @@TEXTSIZE",
        vec![],
        1,
    )?;
    let [row] = rows.as_slice() else {
        return Err(unexpected());
    };
    let [state, depth, id, options, text_size] = row.as_slice() else {
        return Err(unexpected());
    };
    let state = TransactionState::from_odbc_observation(
        i16::try_from(int(&state.value)?).map_err(|_| unexpected())?,
        i32::try_from(int(&depth.value)?).map_err(|_| unexpected())?,
    )?;
    let id = if state == TransactionState::Inactive {
        None
    } else {
        Some(int(&id.value)?)
    };
    let settings = WriteSettings {
        options: int(&options.value)?,
        text_size: int(&text_size.value)?,
    };
    Ok((Observation { state, id }, settings))
}

struct Batch<'conn, 'op> {
    conn: &'conn Connection<'conn>,
    op: &'op Operation,
    savepoint: Option<String>,
    native: Observation,
    start: Instant,
}

impl<'conn, 'op> Batch<'conn, 'op> {
    fn open(
        worker: &mut Worker<'_>,
        conn: &'conn Connection<'conn>,
        op: &'op Operation,
        control: &Operation,
        tracked: Option<i64>,
    ) -> Result<Self> {
        let (initial, settings) = observe(worker, control)?;
        if initial.id != tracked || matches!(initial.state, TransactionState::RollbackOnly { .. }) {
            return Err(transaction_failed());
        }
        settings.validate()?;
        let savepoint =
            tracked.map(|_| format!("s{}", &uuid::Uuid::new_v4().simple().to_string()[..31]));
        let sql = savepoint.as_ref().map_or_else(
            || "BEGIN TRANSACTION".to_owned(),
            |name| format!("SAVE TRANSACTION {name}"),
        );
        let action = execute_action(conn, control, &sql);
        let Ok((native, _)) = observe(worker, control) else {
            worker.retired = true;
            return Err(outcome_unknown());
        };
        match action {
            Ok(()) if savepoint.is_some() && native == initial => {}
            Ok(())
                if savepoint.is_none()
                    && matches!(native.state, TransactionState::Committable { depth } if depth.get() == 1) =>
                {}
            Err(error) if native == initial && !connection_lost(&error) => return Err(error),
            _ => {
                worker.retired = true;
                return Err(outcome_unknown());
            }
        }
        Ok(Self {
            conn,
            op,
            savepoint,
            native,
            start: Instant::now(),
        })
    }

    fn check_row(&self, worker: &Worker<'_>) -> Result<()> {
        if self.op.cancel.is_cancelled() {
            return Err(cancelled());
        }
        if self.start.elapsed() > BATCH_TIME {
            return Err(limit());
        }
        let (observed, settings) = observe(worker, self.op)?;
        if observed != self.native {
            return Err(transaction_failed());
        }
        settings.validate()
    }

    fn output(&self, sql: &str, params: Vec<Value>) -> Result<Option<Row>> {
        let params = (!params.is_empty()).then(|| bind(params)).transpose()?;
        let mut statement = StatementHandle::new(self.conn, STATEMENT_SECONDS)?;
        statement.execute(self.op, sql, params)?;
        let mut output = None;
        loop {
            let cols = columns(&mut statement)?;
            if !cols.is_empty() {
                if output.is_some() {
                    return Err(unexpected());
                }
                let row = next_row(&mut statement, self.op, &cols)?;
                if row.is_some() && statement.fetch(self.op)? {
                    return Err(Error::failed_precondition(
                        ErrorCode::TABLE_DATA_ROWS_AFFECTED_MISMATCH,
                        "SQL Server returned multiple rows for a single row write",
                    ));
                }
                output = Some(row);
            }
            if !statement.more(self.op)? {
                return output.ok_or_else(unexpected);
            }
        }
    }

    fn settle<T>(
        &self,
        worker: &mut Worker<'_>,
        control: &Operation,
        result: Result<(T, bool)>,
    ) -> Result<T> {
        let disconnected = result.as_ref().is_err_and(connection_lost);
        let interrupted = self.op.interrupted.load(Ordering::Acquire)
            && !self.op.native_ack.load(Ordering::Acquire);
        if disconnected || interrupted {
            worker.retired = true;
            return Err(outcome_unknown());
        }

        let Ok((observed, _)) = observe(worker, control) else {
            worker.retired = true;
            return Err(outcome_unknown());
        };
        if observed.id != self.native.id {
            if observed.state == TransactionState::Inactive {
                worker.reconcile_after_read()?;
                return Err(transaction_failed());
            }
            worker.retired = true;
            return Err(outcome_unknown());
        }
        let commit = result.as_ref().is_ok_and(|(_, commit)| *commit);
        if self.savepoint.is_some() && observed != self.native {
            return Err(transaction_failed());
        }
        let sql = match (&self.savepoint, commit && observed == self.native) {
            (None, true) => "COMMIT TRANSACTION".to_owned(),
            (None, false) => "ROLLBACK TRANSACTION".to_owned(),
            (Some(_), true) => return result.map(|(report, _)| report),
            (Some(name), false) => format!("ROLLBACK TRANSACTION {name}"),
        };
        let confirmed = execute_action(self.conn, control, &sql).is_ok()
            && observe(worker, control).is_ok_and(|(after, _)| {
                if self.savepoint.is_some() {
                    after == self.native
                } else {
                    after.state == TransactionState::Inactive
                }
            });
        if !confirmed {
            worker.retired = true;
            return Err(outcome_unknown());
        }
        if commit && observed != self.native {
            return Err(transaction_failed());
        }
        result.map(|(report, _)| report)
    }
}

fn in_batch<T>(
    worker: &mut Worker<'_>,
    conn: &Connection<'_>,
    op: &Operation,
    tracked: Option<i64>,
    run: impl FnOnce(&Worker<'_>, &Batch<'_, '_>) -> Result<(T, bool)>,
) -> Result<T> {
    // A row-change cancellation must never interrupt transaction settlement. Detached
    // control commands still have native statement timeouts.
    let control = internal_operation();
    let batch = Batch::open(worker, conn, op, &control, tracked).map_err(write_permission)?;
    let result = run(worker, &batch).map_err(write_permission);
    batch.settle(worker, &control, result)
}

fn execute_action(conn: &Connection<'_>, op: &Operation, sql: &str) -> Result<()> {
    let mut statement = StatementHandle::new(conn, STATEMENT_SECONDS)?;
    statement.execute(op, sql, None)?;
    while statement.more(op)? {}
    Ok(())
}

fn write_permission(error: Error) -> Error {
    if error.category() == ErrorCategory::PermissionDenied {
        permission_denied()
    } else {
        error
    }
}

fn permission_denied() -> Error {
    Error::new(
        ErrorCode::TABLE_DATA_PERMISSION_DENIED,
        ErrorCategory::PermissionDenied,
        "SQL Server denied permission for the structured row write",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_driver_api::{PrimaryKeyColumn, QualifiedName};

    #[test]
    fn requires_textsize_that_cannot_truncate_sql_server_lobs() {
        let settings = |text_size| WriteSettings {
            options: ANSI_WARNINGS,
            text_size,
        };
        assert!(settings(-1).validate().is_ok());
        assert!(settings(i64::from(i32::MAX)).validate().is_ok());
        for text_size in [-2, 0, 1, 4096, i64::from(i32::MAX) - 1] {
            assert_eq!(
                settings(text_size).validate().unwrap_err().code(),
                ErrorCode::TABLE_DATA_READ_ONLY
            );
        }
    }

    #[test]
    fn accepts_only_session_owned_database_schema_table_references() {
        let session = SessionId::new();
        let mut object = ObjectRef {
            session_id: session,
            qualified_name: QualifiedName::new(Some("db]".into()), Some("data".into()), "t]"),
            kind: ObjectKind::Table,
        };
        assert_eq!(
            write_target(session, &object)
                .unwrap()
                .qualified_sql()
                .unwrap(),
            "[db]]].[data].[t]]]"
        );
        assert!(write_target(SessionId::new(), &object).is_err());
        object.qualified_name.catalog = None;
        assert_eq!(
            write_target(session, &object).err().unwrap().code(),
            ErrorCode::CONFIG_INVALID
        );
        object.qualified_name.catalog = Some("db".into());
        object.qualified_name.schema = None;
        assert!(write_target(session, &object).is_err());
        object.kind = ObjectKind::View;
        assert_eq!(
            write_target(session, &object).err().unwrap().code(),
            ErrorCode::TABLE_DATA_READ_ONLY
        );
    }

    #[test]
    fn original_comparison_rejects_truncation_case_changes_and_offset_changes() {
        let text = Value::Text("雪abc".into());
        assert!(identical(&Cell::new(text.clone()), &text));
        assert!(!identical(&Cell::new(Value::Text("雪ABC".into())), &text));
        assert!(!identical(
            &Cell {
                value: text.clone(),
                truncated: true
            },
            &text
        ));
        assert!(identical(&Cell::new(Value::Null), &Value::Null));
        assert!(!identical(
            &Cell::new(Value::Float(-0.0)),
            &Value::Float(0.0)
        ));
        let utc = time::OffsetDateTime::UNIX_EPOCH;
        let other = utc.to_offset(time::UtcOffset::from_hms(1, 0, 0).unwrap());
        assert!(!identical(
            &Cell::new(Value::Timestamp(utc)),
            &Value::Timestamp(other)
        ));
    }

    #[test]
    fn update_uses_only_verified_identifiers_and_bound_input_values() {
        let mut table = Table {
            sql: "[db].[data].[t]".into(),
            identity: TableIdentity {
                id: 1,
                version: "1".into(),
                key_len: 1,
            },
            key: PrimaryKey::new(vec![PrimaryKeyColumn {
                name: "id".into(),
                position: 1,
            }]),
            columns: vec![
                WriteColumn {
                    name: "id".into(),
                    sql: "[id]".into(),
                    write: ColumnWrite::Generated,
                    masked: false,
                    computed: false,
                    can_update: false,
                },
                WriteColumn {
                    name: "a]b".into(),
                    sql: "[a]]b]".into(),
                    write: ColumnWrite::Optional,
                    masked: false,
                    computed: false,
                    can_update: true,
                },
            ],
        };
        let value = Value::Text("O'Brien; ? ] 雪".into());
        let change = RowChange::Update {
            key: RowKey::new(vec![Value::Int(1)]),
            changes: vec![ColumnChange {
                column: "a]b".into(),
                value: value.clone(),
            }],
            expected_rows_affected: 1,
        };
        let (sql, parameters) = table.change_statement(&change, "[id] = ?", "1").unwrap();
        assert_eq!(
            sql,
            "UPDATE [db].[data].[t] SET [a]]b] = ? OUTPUT 1 WHERE [id] = ?"
        );
        assert_eq!(parameters, vec![value]);
        let identity = ColumnChange {
            column: "id".into(),
            value: Value::Int(2),
        };
        assert_eq!(
            table.write_columns(&[identity]).err().unwrap().code(),
            ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE
        );
        table.columns[1].can_update = false;
        assert_eq!(
            table
                .check_update_permissions(&[change])
                .unwrap_err()
                .code(),
            ErrorCode::TABLE_DATA_PERMISSION_DENIED
        );
        table.columns[1].masked = true;
        assert_eq!(
            table.observable_column("a]b").err().unwrap().code(),
            ErrorCode::TABLE_DATA_READ_ONLY
        );
        table.columns[0].computed = true;
        assert_eq!(
            table.key_columns().unwrap_err().code(),
            ErrorCode::TABLE_DATA_READ_ONLY
        );
    }
}
