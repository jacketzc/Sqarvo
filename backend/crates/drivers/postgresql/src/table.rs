use async_trait::async_trait;
use futures_util::TryStreamExt;
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::metadata::DescribedColumn;
use sqarvo_driver_api::table_data::{
    InsertOutcome, InsertRowResult, classify_rows_affected, invalid_change, no_primary_key,
    read_only_object,
};
use sqarvo_driver_api::{
    BrowseOptions, ColumnMeta, FilterOperator, InsertReport, InsertRowsRequest, ObjectRef,
    PageRequest, PrimaryKey, ReadOnlyReason, Row, RowChange, RowChangeCancel, RowChangeReport,
    RowChangeRequest, RowChangeResult, RowKey, RowOrder, SortDirection, TableDataProvider,
    TablePage, TotalKind, Value,
};
use tokio_postgres::{Statement, types::ToSql};
use uuid::Uuid;

use crate::catalog::{get, invalid_scope, quote};
use crate::error::{invalid_value, unsupported};
use crate::session::Session;
use crate::value::{Bind, PAGE_BYTES, columns, decode_row};

const MAX_OPTIONS: usize = 64;

fn bind<'a>(statement: &Statement, values: &'a [Value]) -> Result<Vec<Bind<'a>>> {
    if statement.params().len() != values.len() {
        return Err(invalid_value());
    }
    values
        .iter()
        .zip(statement.params())
        .map(|(value, ty)| Bind::checked(value, ty))
        .collect()
}

fn refs<'a>(params: &'a [Bind<'_>]) -> Vec<&'a (dyn ToSql + Sync)> {
    params
        .iter()
        .map(|value| value as &(dyn ToSql + Sync))
        .collect()
}

/// A driver-owned transaction or savepoint. Dropping it before settlement
/// retires the physical connection so no later command can accidentally commit.
struct WriteScope<'a> {
    session: &'a Session,
    savepoint: Option<String>,
    settled: bool,
}

impl<'a> WriteScope<'a> {
    async fn open(session: &'a Session, outer: bool, read_only: bool) -> Result<Self> {
        let savepoint = outer.then(|| format!("sqarvo_{}", Uuid::new_v4().simple()));
        let sql = savepoint.as_ref().map_or_else(
            || {
                if read_only {
                    "BEGIN READ ONLY".to_owned()
                } else {
                    "BEGIN".to_owned()
                }
            },
            |name| format!("SAVEPOINT {name}"),
        );
        session.bounded(session.client.batch_execute(&sql)).await?;
        Ok(Self {
            session,
            savepoint,
            settled: false,
        })
    }

    async fn finish(mut self, commit: bool) -> Result<()> {
        let sql = match (&self.savepoint, commit) {
            (None, true) => "COMMIT".to_owned(),
            (None, false) => "ROLLBACK".to_owned(),
            (Some(name), true) => format!("RELEASE SAVEPOINT {name}"),
            (Some(name), false) => {
                format!("ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name}")
            }
        };
        self.session
            .bounded(self.session.client.batch_execute(&sql))
            .await?;
        self.settled = true;
        Ok(())
    }
}

impl Drop for WriteScope<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.session.retire();
        }
    }
}

struct Table {
    sql: String,
    key: PrimaryKey,
    columns: Vec<DescribedColumn>,
}

impl Table {
    fn column(&self, name: &str) -> Result<&DescribedColumn> {
        self.columns
            .iter()
            .find(|column| column.column.name == name)
            .ok_or_else(|| invalid_scope("Unknown PostgreSQL table column"))
    }

    fn writable_column(&self, name: &str, insert: bool) -> Result<String> {
        let column = self.column(name)?;
        if column.generated == Some(true) || (insert && column.identity == Some("always")) {
            return Err(Error::failed_precondition(
                ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE,
                "PostgreSQL column is generated",
            ));
        }
        Ok(quote(name))
    }

    fn key_sql(&self) -> Vec<String> {
        self.key
            .columns
            .iter()
            .map(|column| quote(&column.name))
            .collect()
    }

    fn filters(&self, options: &BrowseOptions) -> Result<(Vec<String>, Vec<Value>)> {
        let mut clauses = Vec::new();
        let mut values = Vec::new();
        for condition in options.filter.iter().flat_map(|filter| &filter.conditions) {
            let column = &self.column(&condition.column)?.column;
            let name = quote(&column.name);
            let operator = match condition.operator {
                FilterOperator::Eq => "=",
                FilterOperator::Ne => "<>",
                FilterOperator::Lt => "<",
                FilterOperator::Le => "<=",
                FilterOperator::Gt => ">",
                FilterOperator::Ge => ">=",
                FilterOperator::Like => "LIKE",
                FilterOperator::IsNull => "IS NULL",
                FilterOperator::IsNotNull => "IS NOT NULL",
            };
            if condition.operator.requires_value() {
                let value = condition
                    .value
                    .as_ref()
                    .filter(|value| !value.is_null())
                    .ok_or_else(|| {
                        invalid_scope("PostgreSQL comparison requires a non-null value")
                    })?;
                if condition.operator == FilterOperator::Like
                    && (!matches!(value, Value::Text(_))
                        || !matches!(
                            column.column_type,
                            sqarvo_driver_api::ColumnType::Text { .. }
                        ))
                {
                    return Err(invalid_scope(
                        "PostgreSQL LIKE requires a text column and pattern",
                    ));
                }
                values.push(value.clone());
                clauses.push(format!("{name} {operator} ${}", values.len()));
            } else {
                clauses.push(format!("{name} {operator}"));
            }
        }
        Ok((clauses, values))
    }

    fn order(&self, options: &BrowseOptions) -> Result<Vec<String>> {
        let mut keys = Vec::with_capacity(options.sort.len() + self.key.len());
        for sort in &options.sort {
            let column = quote(&self.column(&sort.column)?.column.name);
            let direction = match sort.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            keys.push(format!("{column} {direction}"));
        }
        for column in &self.key.columns {
            if !options.sort.iter().any(|sort| sort.column == column.name) {
                keys.push(format!("{} ASC", quote(&column.name)));
            }
        }
        Ok(keys)
    }
}

impl Session {
    async fn table_target(&self, object: &ObjectRef, write: bool) -> Result<(Table, u32, String)> {
        let (schema, name) = self.relation_scope(object)?;
        let (oid, kind) = self.relation(object).await?;
        let qualified = format!("{}.{}", quote(schema), quote(name));
        if write {
            if kind != "r" {
                return Err(read_only_object());
            }
            self.bounded(self.client.batch_execute(&format!(
                "LOCK TABLE ONLY {qualified} IN ROW EXCLUSIVE MODE"
            )))
            .await?;
            if self.relation(object).await?.0 != oid {
                return Err(Error::failed_precondition(
                    ErrorCode::SCHEMA_STALE,
                    "PostgreSQL table changed before it could be locked",
                ));
            }
        }
        let key = self.read_primary_key(oid).await?;
        if write && key.is_empty() {
            return Err(no_primary_key());
        }
        let columns = self.describe_relation(oid).await?;
        let sql = if kind == "r" {
            format!("ONLY {qualified}")
        } else {
            qualified
        };
        Ok((Table { sql, key, columns }, oid, kind))
    }

    async fn browse_read_only(
        &self,
        oid: u32,
        kind: &str,
        key: &PrimaryKey,
    ) -> Result<Option<ReadOnlyReason>> {
        let status = self
            .bounded(self.client.query_one(
                "SELECT pg_catalog.current_setting('transaction_read_only') = 'on',
                    pg_catalog.has_table_privilege($1::pg_catalog.oid, 'UPDATE, DELETE')",
                &[&oid],
            ))
            .await?;
        Ok(if get::<bool>(&status, 0)? {
            Some(ReadOnlyReason::ConnectionReadOnly)
        } else if key.is_empty() {
            Some(ReadOnlyReason::NoPrimaryKey)
        } else if kind != "r" || !get::<bool>(&status, 1)? {
            Some(ReadOnlyReason::DriverUnsupported)
        } else {
            None
        })
    }

    async fn table_page_rows(
        &self,
        sql: &str,
        values: &[Value],
        page_rows: usize,
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>, bool)> {
        let statement = self.bounded(self.client.prepare(sql)).await?;
        let params = bind(&statement, values)?;
        let result_columns = columns(&statement);
        let (rows, more) = self
            .bounded(async {
                let stream = self.client.query_raw(&statement, params).await?;
                let mut stream = std::pin::pin!(stream);
                let mut output = Vec::new();
                let mut bytes = 0;
                while let Some(native) = stream.as_mut().try_next().await? {
                    if output.len() == page_rows {
                        return Ok(Ok((output, true)));
                    }
                    let (row, size) = match decode_row(&native) {
                        Ok(row) => row,
                        Err(error) => return Ok(Err(error)),
                    };
                    if bytes + size > PAGE_BYTES {
                        return Ok(Ok((output, true)));
                    }
                    bytes += size;
                    output.push(row);
                }
                Ok(Ok((output, false)))
            })
            .await??;
        Ok((result_columns, rows, more))
    }

    async fn load_browse_page(
        &self,
        object: &ObjectRef,
        table: &Table,
        page: &PageRequest,
        options: &BrowseOptions,
        (conditions, values): (&[String], &[Value]),
        keyset: bool,
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>, bool, Option<String>)> {
        let order = table.order(options)?;
        let order_by = if order.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", order.join(", "))
        };
        let limit = page.effective_page_size();
        let offset = i64::try_from(options.offset_or_zero())
            .map_err(|_| invalid_scope("PostgreSQL offset exceeds its native range"))?;
        let sql = format!(
            "SELECT * FROM {}{}{order_by} LIMIT {} OFFSET {offset}",
            table.sql,
            predicate(conditions),
            limit + 1
        );
        let (mut columns, rows, has_more) =
            self.table_page_rows(&sql, values, limit as usize).await?;
        for column in &mut columns {
            if let Some(known) = table
                .columns
                .iter()
                .find(|meta| meta.column.name == column.name)
            {
                *column = known.column.clone();
            }
        }
        let next_page_token = if let Some(last) = rows
            .last()
            .filter(|_| has_more && keyset && !table.key.is_empty())
        {
            let key = table
                .key
                .columns
                .iter()
                .map(|pk| {
                    let index = columns
                        .iter()
                        .position(|column| column.name == pk.name)
                        .ok_or_else(|| {
                            Error::internal("PostgreSQL primary key column is missing")
                        })?;
                    let cell = &last[index];
                    if cell.truncated {
                        return Err(unsupported(
                            "PostgreSQL primary key is too large for a lossless cursor",
                        ));
                    }
                    Ok(cell.value.clone())
                })
                .collect::<Result<Vec<_>>>()?;
            Some(sqarvo_metadata::encode_table_cursor(object, &key)?)
        } else {
            None
        };
        Ok((columns, rows, has_more, next_page_token))
    }

    async fn count_rows(
        &self,
        options: &BrowseOptions,
        outer: bool,
        sql: &str,
        values: &[Value],
    ) -> Result<(Option<u64>, bool)> {
        if !options.include_total {
            return Ok((None, false));
        }
        let scope = WriteScope::open(self, outer, true).await?;
        let result = async {
            let requested = options.effective_total_timeout();
            let row = self
                .bounded(self.client.query_one(
                    "SELECT pg_catalog.current_setting('statement_timeout')",
                    &[],
                ))
                .await?;
            let configured: String = get(&row, 0)?;
            // PostgreSQL accepts a normalized unit here; use the smaller of
            // the user's existing limit and this operation's requested limit.
            let active = parse_pg_timeout(&configured);
            let limit = active.map_or(requested, |active| active.min(requested));
            let setting = format!("{}ms", limit.as_millis().max(1));
            self.bounded(self.client.query_one(
                "SELECT pg_catalog.set_config('statement_timeout', $1, true)",
                &[&setting],
            ))
            .await?;
            let statement = self.bounded(self.client.prepare(sql)).await?;
            let params = bind(&statement, values)?;
            let row = self
                .bounded(self.client.query_one(&statement, &refs(&params)))
                .await?;
            let count: i64 = get(&row, 0)?;
            u64::try_from(count)
                .map_err(|_| Error::internal("PostgreSQL returned a negative row count"))
        }
        .await;
        scope.finish(false).await?;
        match result {
            Ok(count) => Ok((Some(count), false)),
            Err(error) if error.code() == ErrorCode::QUERY_CANCELLED => Ok((None, true)),
            Err(error) => Err(error),
        }
    }

    async fn change_one(&self, table: &Table, change: &RowChange) -> Result<u64> {
        if !change.key().matches(&table.key)
            || change.key().values.iter().any(Value::is_null)
            || change.effective_expected_rows() != 1
        {
            return Err(invalid_change(
                "PostgreSQL changes require one complete non-null primary key",
            ));
        }
        let mut values = Vec::new();
        let prefix = match change {
            RowChange::Update { changes, .. } => {
                if changes.is_empty() || changes.len() > table.columns.len() {
                    return Err(invalid_change("Invalid PostgreSQL update column count"));
                }
                let mut seen = std::collections::HashSet::new();
                let mut assignments = Vec::with_capacity(changes.len());
                for change in changes {
                    if !seen.insert(&change.column) {
                        return Err(invalid_change("Duplicate PostgreSQL update column"));
                    }
                    let name = table.writable_column(&change.column, false)?;
                    values.push(change.value.clone());
                    assignments.push(format!("{name} = ${}", values.len()));
                }
                format!("UPDATE {} SET {}", table.sql, assignments.join(", "))
            }
            RowChange::Delete { .. } => format!("DELETE FROM {}", table.sql),
        };
        let start = values.len();
        let predicates = table
            .key_sql()
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{name} = ${}", start + index + 1))
            .collect::<Vec<_>>();
        values.extend(change.key().values.iter().cloned());
        let sql = format!("{prefix} WHERE {}", predicates.join(" AND "));
        let statement = self.bounded(self.client.prepare(&sql)).await?;
        let params = bind(&statement, &values)?;
        self.bounded(self.client.execute(&statement, &refs(&params)))
            .await
    }

    async fn insert_one(
        &self,
        table: &Table,
        row: &sqarvo_driver_api::InsertRow,
    ) -> Result<Option<RowKey>> {
        // INSERT never targets descendants; PostgreSQL doesn't accept ONLY in INSERT.
        let target = table.sql.trim_start_matches("ONLY ");
        let mut names = Vec::with_capacity(row.values.len());
        let mut values = Vec::with_capacity(row.values.len());
        for value in &row.values {
            names.push(table.writable_column(&value.column, true)?);
            values.push(value.value.clone());
        }
        let input = if names.is_empty() {
            "DEFAULT VALUES".to_owned()
        } else {
            format!(
                "({}) VALUES ({})",
                names.join(", "),
                placeholders(1, names.len())
            )
        };
        let sql = format!(
            "INSERT INTO {target} {input} RETURNING {}",
            table.key_sql().join(", ")
        );
        let statement = self.bounded(self.client.prepare(&sql)).await?;
        let params = bind(&statement, &values)?;
        let native = self
            .bounded(self.client.query_opt(&statement, &refs(&params)))
            .await?;
        let Some(native) = native else {
            return Ok(None);
        };
        let (cells, _) = decode_row(&native)?;
        if cells.iter().any(|cell| {
            cell.truncated
                || cell.is_null()
                || matches!(cell.value, Value::Unsupported { .. } | Value::Array(_))
        }) {
            return Err(unsupported(
                "PostgreSQL cannot return an exact, writable primary key",
            ));
        }
        Ok(Some(RowKey::new(
            cells.into_iter().map(|cell| cell.value).collect(),
        )))
    }
}

fn parse_pg_timeout(value: &str) -> Option<std::time::Duration> {
    let n = value
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .parse::<u64>()
        .ok()?;
    let unit = &value[value
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .len()..];
    let factor = match unit {
        "" | "ms" => 1,
        "s" => 1000,
        "min" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    (n != 0).then(|| std::time::Duration::from_millis(n.saturating_mul(factor)))
}

fn placeholders(start: usize, count: usize) -> String {
    (start..start + count)
        .map(|index| format!("${index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn predicate(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    }
}

#[async_trait]
impl TableDataProvider for Session {
    fn supports_browse_sort_filter_total(&self) -> bool {
        true
    }
    fn supports_row_edits(&self) -> bool {
        true
    }
    fn supports_row_insertion(&self) -> bool {
        true
    }
    fn supports_row_change_cancellation(&self) -> bool {
        true
    }

    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        sqarvo_driver_api::MetadataProvider::primary_key(self, object).await
    }

    async fn browse(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<TablePage> {
        if options.sort.len() > MAX_OPTIONS
            || options
                .filter
                .as_ref()
                .is_some_and(|filter| filter.conditions.len() > MAX_OPTIONS)
        {
            return Err(invalid_scope(
                "Too many PostgreSQL sort keys or filter conditions",
            ));
        }
        let cursor = page.page_token.as_deref();
        let keyset = options.offset.is_none()
            && options.sort.is_empty()
            && options
                .filter
                .as_ref()
                .is_none_or(sqarvo_driver_api::Filter::is_empty);
        if cursor.is_some() && !keyset {
            return Err(invalid_scope(
                "PostgreSQL cursor cannot be combined with offset, sorting or filters",
            ));
        }
        let state = self.idle().await?;
        let (table, oid, kind) = self.table_target(object, false).await?;
        let cursor_scope = format!("{}:{oid}:", self.id);
        let (mut conditions, mut values) = table.filters(options)?;
        let base_predicate = predicate(&conditions);
        let base_value_count = values.len();
        if let Some(cursor) = cursor {
            if cursor.len() > 128 * 1024 || table.key.is_empty() {
                return Err(Error::invalid_argument(
                    ErrorCode::TABLE_DATA_CURSOR_INVALID,
                    "Invalid PostgreSQL table cursor",
                ));
            }
            let cursor = cursor.strip_prefix(&cursor_scope).ok_or_else(|| {
                Error::invalid_argument(
                    ErrorCode::TABLE_DATA_CURSOR_INVALID,
                    "PostgreSQL cursor belongs to a different object or session",
                )
            })?;
            let key = sqarvo_metadata::decode_table_cursor(cursor, object, table.key.len())?;
            conditions.push(format!(
                "({}) > ({})",
                table.key_sql().join(", "),
                placeholders(values.len() + 1, key.len())
            ));
            values.extend(key);
        }
        let (columns, rows, has_more, next_page_token) = self
            .load_browse_page(
                object,
                &table,
                page,
                options,
                (&conditions, &values),
                keyset,
            )
            .await?;
        let count = format!(
            "SELECT pg_catalog.count(*) FROM {}{base_predicate}",
            table.sql
        );
        let (total_rows, total_skipped) = self
            .count_rows(
                options,
                state.in_transaction(),
                &count,
                &values[..base_value_count],
            )
            .await?;
        let order = if table.key.is_empty() {
            RowOrder::Unstable
        } else if options.sort.is_empty() {
            RowOrder::PrimaryKeyAscending
        } else {
            RowOrder::RequestedSort
        };
        let reason = self.browse_read_only(oid, &kind, &table.key).await?;
        Ok(TablePage {
            columns,
            rows,
            next_page_token: next_page_token.map(|token| format!("{cursor_scope}{token}")),
            has_more,
            read_only: reason.is_some(),
            read_only_reason: reason,
            ordering: order,
            total_rows,
            total_kind: if total_rows.is_some() {
                TotalKind::Exact
            } else {
                TotalKind::Unknown
            },
            total_skipped,
        })
    }

    async fn apply_row_changes(
        &self,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<RowChangeReport> {
        if request.query_guard.is_some() {
            return Err(unsupported(
                "PostgreSQL query-result edit targets are not proven",
            ));
        }
        let state = self.idle().await?;
        let scope = WriteScope::open(self, state.in_transaction(), false).await?;
        let result = async {
            let (table, _, _) = self.table_target(&request.object, true).await?;
            let changes = request.effective_changes();
            let mut report = RowChangeReport {
                deferred: request.deferred_changes(),
                ..Default::default()
            };
            for (index, change) in changes.iter().enumerate() {
                if cancel.is_cancelled() {
                    report.cancelled = true;
                    report.executed_changes = report.results.len();
                    report.results.clear();
                    break;
                }
                let affected = self.change_one(&table, change).await?;
                if affected > 1 {
                    return Err(Error::failed_precondition(
                        ErrorCode::TABLE_DATA_ROWS_AFFECTED_MISMATCH,
                        "PostgreSQL changed more than one primary-key row",
                    ));
                }
                report.results.push(RowChangeResult {
                    index,
                    outcome: classify_rows_affected(1, affected),
                });
            }
            Ok(report)
        }
        .await;
        scope
            .finish(result.as_ref().is_ok_and(|report| !report.cancelled))
            .await?;
        result
    }

    async fn insert_rows(&self, request: InsertRowsRequest) -> Result<InsertReport> {
        request.validate()?;
        if request.query_guard.is_some() {
            return Err(unsupported(
                "PostgreSQL query-result insert targets are not proven",
            ));
        }
        let state = self.idle().await?;
        let batch = WriteScope::open(self, state.in_transaction(), false).await?;
        let result = async {
            let (table, _, _) = self.table_target(&request.object, true).await?;
            let mut report = InsertReport {
                deferred: request.deferred_rows(),
                ..Default::default()
            };
            for (index, row) in request.effective_rows().iter().enumerate() {
                let scope = WriteScope::open(self, true, false).await?;
                let result = self.insert_one(&table, row).await.and_then(|key| {
                    key.ok_or_else(|| {
                        Error::failed_precondition(
                            ErrorCode::TABLE_DATA_ROWS_AFFECTED_MISMATCH,
                            "PostgreSQL INSERT returned no primary key",
                        )
                    })
                });
                scope.finish(result.is_ok()).await?;
                let row = match result {
                    Ok(key) => InsertRowResult {
                        index,
                        outcome: InsertOutcome::Inserted { rows_affected: 1 },
                        key: Some(key),
                        message: None,
                    },
                    Err(error) => InsertRowResult {
                        index,
                        outcome: InsertOutcome::Failed { code: error.code() },
                        key: None,
                        message: Some(error.message().to_owned()),
                    },
                };
                report.results.push(row);
            }
            if report.has_failures() {
                report.rolled_back = true;
                for row in &mut report.results {
                    row.key = None;
                }
            }
            Ok(report)
        }
        .await;
        batch
            .finish(result.as_ref().is_ok_and(|report| !report.rolled_back))
            .await?;
        result
    }
}
