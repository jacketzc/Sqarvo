//! Read-only table browsing with server-side filtering, sorting and a forward-only cursor.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::table_data::{FilterOperator, ReadOnlyReason, RowOrder, TotalKind};
use sqarvo_driver_api::{
    BrowseOptions, ColumnMeta, DriverSession, MetadataProvider, ObjectKind, ObjectRef, PageRequest,
    PrimaryKey, TableDataProvider, TablePage, Value,
};

use crate::metadata::{Target, describe, primary_key};
use crate::native::{Operation, closed, invalid, limit, unsupported};
use crate::session::Session;
use crate::worker::{LiveCursor, Worker, identifier, int, unexpected};

pub(super) struct BrowseCursor<'conn> {
    object: ObjectRef,
    options: BrowseOptions,
    ordering: RowOrder,
    read_only_reason: ReadOnlyReason,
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

    async fn browse(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<TablePage> {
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
) -> Result<TablePage> {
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
        read_only: true,
        read_only_reason: Some(browse.read_only_reason),
        ordering: browse.ordering,
        total_rows: browse.total,
        total_kind: if browse.total.is_some() {
            TotalKind::Exact
        } else {
            TotalKind::Unknown
        },
        total_skipped: browse.skipped,
    };
    if table_page.has_more {
        worker.browse = Some(browse);
    }
    Ok(table_page)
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
        sql.push_str(" OFFSET ? ROWS");
    }
    let cursor = worker.open_browse(op, &sql, values)?;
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
        read_only_reason: if pk.is_empty() {
            ReadOnlyReason::NoPrimaryKey
        } else {
            ReadOnlyReason::DriverUnsupported
        },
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
    // Scope the deadline to the count statement. The page's separate operation can still run
    // after acknowledged cancellation of the count.
    let count = Arc::new(Operation::new(QueryCancellation::new(
        operation.cancel.id(),
    )));
    let deadline = count.clone();
    let (finished, done) = tokio::sync::oneshot::channel();
    let expires = tokio::time::Instant::now() + timeout;
    tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep_until(expires) => { deadline.request_cancel(); }
            _ = done => {}
        }
    });
    let sql = format!("SELECT COUNT_BIG(*) FROM {table}{predicate}");
    let result = worker.read_internal(&count, &sql, values, 1);
    let _ = finished.send(());
    if count.interrupted.load(Ordering::Acquire) && !count.native_ack.load(Ordering::Acquire) {
        worker.retired = true;
        return Err(closed());
    }
    match result {
        Ok(_) if tokio::time::Instant::now() >= expires => Ok((None, true)),
        Ok(rows) => {
            let cell = rows
                .first()
                .and_then(|row| row.first())
                .ok_or_else(unexpected)?;
            let count = u64::try_from(int(&cell.value)?).map_err(|_| unexpected())?;
            Ok((Some(count), false))
        }
        Err(err)
            if matches!(
                err.category(),
                ErrorCategory::Cancelled | ErrorCategory::Timeout
            ) =>
        {
            worker.reconcile_after_read()?;
            Ok((None, true))
        }
        Err(err) if err.category() == ErrorCategory::PermissionDenied => Ok((None, false)),
        Err(err) => Err(err),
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
            FilterOperator::Eq => "= ?",
            FilterOperator::Ne => "<> ?",
            FilterOperator::Lt => "< ?",
            FilterOperator::Le => "<= ?",
            FilterOperator::Gt => "> ?",
            FilterOperator::Ge => ">= ?",
            FilterOperator::Like => "LIKE ?",
            FilterOperator::IsNull => "IS NULL",
            FilterOperator::IsNotNull => "IS NOT NULL",
        };
        match (condition.operator.requires_value(), &condition.value) {
            (true, Some(value)) if !value.is_null() => values.push(value.clone()),
            (false, None) => {}
            _ => return Err(invalid("Invalid SQL Server browse filter value")),
        }
        clauses.push(format!("{column} {operator}"));
    }
    Ok((format!(" WHERE {}", clauses.join(" AND ")), values))
}
