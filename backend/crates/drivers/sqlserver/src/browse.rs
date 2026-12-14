//! Table browsing with server-side filtering, sorting and a forward-only cursor.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::table_data::{
    FilterOperator, InsertReport, InsertRowsRequest, ReadOnlyReason, RowChangeCancel,
    RowChangeReport, RowChangeRequest, RowOrder, TotalKind,
};
use sqarvo_driver_api::{
    BrowseOptions, ColumnMeta, DriverSession, MetadataProvider, ObjectKind, ObjectRef, PageRequest,
    PrimaryKey, QueryEditTarget, TableDataProvider, TablePage, Value,
};

use crate::metadata::{Target, describe, primary_key, unlimited_rows_batch};
use crate::native::{Operation, connection_lost, invalid, limit, unsupported};
use crate::session::Session;
use crate::worker::{LiveCursor, Worker, identifier, int, outcome_unknown, unexpected};

pub(super) struct BrowseCursor<'conn> {
    object: ObjectRef,
    options: BrowseOptions,
    ordering: RowOrder,
    read_only_reason: Option<ReadOnlyReason>,
    edit_target: Option<QueryEditTarget>,
    total: Option<u64>,
    skipped: bool,
    cursor: LiveCursor<'conn>,
}

#[async_trait]
impl TableDataProvider for Session {
    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        MetadataProvider::primary_key(self, object).await
    }

    fn supports_browse_sort_filter_total(&self) -> bool {
        true
    }

    fn supports_row_edits(&self) -> bool {
        true
    }

    fn requires_browse_edit_target(&self) -> bool {
        true
    }

    fn supports_row_change_cancellation(&self) -> bool {
        true
    }

    fn supports_row_insertion(&self) -> bool {
        true
    }

    async fn apply_row_changes(
        &self,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<RowChangeReport> {
        self.apply_browse_row_changes(request, cancel)
            .await
            .map(|(report, _)| report)
    }

    async fn apply_browse_row_changes(
        &self,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<(RowChangeReport, Vec<Option<sqarvo_driver_api::Row>>)> {
        let cancel = cancel.clone();
        let session = self.session_id();
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.apply_row_changes(op, session, &request, &cancel),
            outcome_unknown,
        )?
        .await
    }

    async fn insert_rows(&self, request: InsertRowsRequest) -> Result<InsertReport> {
        let session = self.session_id();
        self.auxiliary(
            QueryCancellation::new(QueryId::new()),
            move |worker, op| worker.insert_rows(op, session, &request),
            outcome_unknown,
        )?
        .await
    }

    async fn browse(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<TablePage> {
        self.browse_with_edit_target(object, page, options)
            .await
            .map(|(page, _)| page)
    }

    async fn browse_with_edit_target(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<(TablePage, Option<QueryEditTarget>)> {
        if !matches!(object.kind, ObjectKind::Table | ObjectKind::View) {
            return Err(unsupported("SQL Server browsing requires a table or view"));
        }
        let target = Target::new(self.session_id(), object)?;
        if page.page_token.is_some() && options.offset.is_some() {
            return Err(invalid(
                "SQL Server browse offset and continuation are mutually exclusive",
            ));
        }
        let object = object.clone();
        let options = options.clone();
        let page = page.clone();
        self.browse_command(move |worker, op| browse(worker, op, object, &page, options, &target))?
            .await
    }
}

fn cursor_invalid() -> Error {
    Error::invalid_argument(
        ErrorCode::TABLE_DATA_CURSOR_INVALID,
        "SQL Server browse continuation has expired or its scope changed",
    )
}

fn browse(
    worker: &mut Worker<'_>,
    op: &Operation,
    object: ObjectRef,
    page: &PageRequest,
    options: BrowseOptions,
    target: &Target,
) -> Result<(TablePage, Option<QueryEditTarget>)> {
    let mut browse = if let Some(token) = page.page_token.as_deref() {
        let state = worker.browse.as_ref().ok_or_else(cursor_invalid)?;
        if state.cursor.token.as_deref() != Some(token)
            || state.object != object
            || state.options.sort != options.sort
            || state.options.filter != options.filter
            || state.options.include_total != options.include_total
        {
            return Err(cursor_invalid());
        }
        worker.browse.take().ok_or_else(cursor_invalid)?
    } else {
        worker.browse = None;
        open(worker, op, object, options, target)?
    };
    let result = browse.cursor.read(op, Some(page.effective_page_size()))?;
    let table_page = TablePage {
        columns: browse.cursor.columns.clone(),
        rows: result.rows,
        next_page_token: result.next_cursor,
        has_more: result.has_more,
        read_only: browse.read_only_reason.is_some(),
        read_only_reason: browse.read_only_reason,
        ordering: browse.ordering,
        total_rows: browse.total,
        total_kind: if browse.total.is_some() {
            TotalKind::Exact
        } else {
            TotalKind::Unknown
        },
        total_skipped: browse.skipped,
    };
    let mut edit_target = browse.edit_target.clone();
    if let Some(target) = &mut edit_target {
        // Use the actual wire projection, preserving the name and column order seen by the user.
        target.columns.clone_from(&table_page.columns);
    }
    if table_page.has_more {
        worker.browse = Some(browse);
    }
    Ok((table_page, edit_target))
}

fn open<'conn>(
    worker: &mut Worker<'conn>,
    op: &Operation,
    object: ObjectRef,
    options: BrowseOptions,
    target: &Target,
) -> Result<BrowseCursor<'conn>> {
    let id = target.id(worker, op)?;
    let pk = primary_key(worker, op, target, id)?;
    let columns: Vec<_> = describe(worker, op, target, id)?
        .into_iter()
        .map(|item| item.column)
        .collect();
    let table = target.qualified_sql()?;
    let order = order_sql(&options, &columns, &pk)?;
    let (predicate, mut values) = where_sql(&options, &columns)?;
    let edit_target = if !pk.is_empty() && object.kind == ObjectKind::Table {
        crate::row_write::browse_edit_version(worker, op, target)?.map(|version| QueryEditTarget {
            object: object.clone(),
            columns: Vec::new(),
            primary_key: pk.clone(),
            can_delete: true,
            version,
        })
    } else {
        None
    };
    let read_only_reason = if pk.is_empty() {
        Some(ReadOnlyReason::NoPrimaryKey)
    } else if edit_target.is_some() {
        None
    } else {
        Some(ReadOnlyReason::DriverUnsupported)
    };
    let (total, skipped) = if options.include_total {
        count(
            worker,
            op,
            &table,
            &predicate,
            values.clone(),
            options.effective_total_timeout(),
        )?
    } else {
        (None, false)
    };
    let mut sql = format!("SELECT * FROM {table}{predicate} ORDER BY {order}");
    if let Some(offset) = options.offset {
        values.push(Value::Int(
            i64::try_from(offset).map_err(|_| invalid("SQL Server browse offset is too large"))?,
        ));
        let position = values.len();
        write!(sql, " OFFSET @p{position} ROWS").map_err(|_| unexpected())?;
    }
    let cursor = worker.open_browse(op, &unlimited_rows_batch(&sql, &values)?, values)?;
    Ok(BrowseCursor {
        object,
        ordering: if pk.is_empty() {
            RowOrder::Unstable
        } else if options.has_requested_sort() {
            RowOrder::RequestedSort
        } else if options.offset.is_none() && !pk.is_empty() {
            RowOrder::PrimaryKeyAscending
        } else {
            RowOrder::Unstable
        },
        options,
        read_only_reason,
        edit_target,
        total,
        skipped,
        cursor,
    })
}

fn count(
    worker: &mut Worker<'_>,
    operation: &Operation,
    table: &str,
    predicate: &str,
    values: Vec<Value>,
    timeout: Duration,
) -> Result<(Option<u64>, bool)> {
    let sql = format!("SELECT COUNT_BIG(*) FROM {table}{predicate}");
    let sql = unlimited_rows_batch(&sql, &values)?;
    // Scope the deadline to the count statement. The page's separate operation can still run
    // after acknowledged cancellation of the count.
    let count = Arc::new(Operation::new(QueryCancellation::new(
        operation.cancel.id(),
    )));
    let cancel_count = count.clone();
    let (finished, done) = tokio::sync::oneshot::channel();
    let deadline = tokio::time::Instant::now() + timeout;
    tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => { cancel_count.request_cancel(); }
            _ = done => {}
        }
    });
    let result = worker.read_internal(&count, &sql, values, 1);
    let expired = tokio::time::Instant::now() >= deadline;
    let _ = finished.send(());
    match count_completion(result, expired)? {
        CountCompletion::Late => Ok((None, true)),
        CountCompletion::Complete(rows) => {
            let cell = rows
                .first()
                .and_then(|row| row.first())
                .ok_or_else(unexpected)?;
            let count = u64::try_from(int(&cell.value)?).map_err(|_| unexpected())?;
            Ok((Some(count), false))
        }
        CountCompletion::Interrupted => {
            worker.reconcile_after_read()?;
            Ok((None, true))
        }
        CountCompletion::PermissionDenied => Ok((None, false)),
    }
}

#[derive(Debug, PartialEq)]
enum CountCompletion<T> {
    Complete(T),
    Late,
    Interrupted,
    PermissionDenied,
}

fn count_completion<T>(result: Result<T>, expired: bool) -> Result<CountCompletion<T>> {
    match result {
        // The completed statement is safe to close even when its count arrived late.
        Ok(_) if expired => Ok(CountCompletion::Late),
        Ok(rows) => Ok(CountCompletion::Complete(rows)),
        Err(error) if connection_lost(&error) => Err(error),
        // A cancelled read can also stop between native calls and never produce HY008.
        Err(error)
            if expired
                || matches!(
                    error.category(),
                    ErrorCategory::Cancelled | ErrorCategory::Timeout
                ) =>
        {
            Ok(CountCompletion::Interrupted)
        }
        Err(error) if error.category() == ErrorCategory::PermissionDenied => {
            Ok(CountCompletion::PermissionDenied)
        }
        Err(error) => Err(error),
    }
}

fn listed(columns: &[ColumnMeta], name: &str) -> Result<String> {
    if columns.iter().any(|column| column.name == name) {
        identifier(name)
    } else {
        Err(invalid("Unknown SQL Server browse column"))
    }
}

fn order_sql(options: &BrowseOptions, columns: &[ColumnMeta], key: &PrimaryKey) -> Result<String> {
    if options.sort.len() > 32 {
        return Err(limit());
    }
    let mut order = Vec::with_capacity(options.sort.len() + key.len());
    for sort in &options.sort {
        order.push(format!(
            "{} {}",
            listed(columns, &sort.column)?,
            sort.direction.as_str()
        ));
    }
    for name in key.column_names() {
        if !options.sort.iter().any(|sort| sort.column == name) {
            order.push(format!("{} ASC", listed(columns, name)?));
        }
    }
    Ok(if order.is_empty() {
        "(SELECT NULL)".to_owned()
    } else {
        order.join(", ")
    })
}

fn where_sql(options: &BrowseOptions, columns: &[ColumnMeta]) -> Result<(String, Vec<Value>)> {
    let Some(filter) = options.filter.as_ref().filter(|filter| !filter.is_empty()) else {
        return Ok((String::new(), Vec::new()));
    };
    if filter.conditions.len() > 64 {
        return Err(limit());
    }
    let mut clauses = Vec::with_capacity(filter.conditions.len());
    let mut values = Vec::new();
    for condition in &filter.conditions {
        let column = listed(columns, &condition.column)?;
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
        match (condition.operator.requires_value(), &condition.value) {
            (true, Some(value)) if !value.is_null() => {
                values.push(value.clone());
                clauses.push(format!("{column} {operator} @p{}", values.len()));
            }
            (false, None) => clauses.push(format!("{column} {operator}")),
            _ => return Err(invalid("Invalid SQL Server browse filter value")),
        }
    }
    Ok((format!(" WHERE {}", clauses.join(" AND ")), values))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_deadline_distinguishes_late_completion_from_unconfirmed_native_state() {
        assert_eq!(
            count_completion(Ok(4), true).unwrap(),
            CountCompletion::Late
        );
        assert_eq!(
            count_completion(Ok(4), false).unwrap(),
            CountCompletion::Complete(4)
        );
        assert_eq!(
            count_completion::<()>(Err(crate::native::cancelled()), true).unwrap(),
            CountCompletion::Interrupted,
        );
        let disconnect = Error::new(
            ErrorCode::from_static("sqlserver.connection_failed"),
            ErrorCategory::Unavailable,
            "fixture connection lost",
        );
        assert!(connection_lost(
            &count_completion::<()>(Err(disconnect), true).unwrap_err()
        ));
    }
}
