use async_trait::async_trait;
use futures_util::TryStreamExt;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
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

use crate::catalog::{NativeRelation, get, invalid_scope, quote};
use crate::error::{commit_error, invalid_value, unsupported};
use crate::query_edit;
use crate::session::{Session, State};
use crate::value::{Bind, PAGE_BYTES, columns, decode_row};

const MAX_OPTIONS: usize = 64;
const MAX_BROWSE_ORIGINS: usize = 256;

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
pub(crate) struct WriteScope<'a> {
    session: &'a Session,
    savepoint: Option<String>,
    settled: bool,
}

impl<'a> WriteScope<'a> {
    pub(crate) async fn open(session: &'a Session, outer: bool, read_only: bool) -> Result<Self> {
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

    pub(crate) async fn finish(mut self, commit: bool) -> Result<()> {
        let sql = match (&self.savepoint, commit) {
            (None, true) => "COMMIT".to_owned(),
            (None, false) => "ROLLBACK".to_owned(),
            (Some(name), true) => format!("RELEASE SAVEPOINT {name}"),
            (Some(name), false) => {
                format!("ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name}")
            }
        };
        let result = self
            .session
            .bounded(self.session.client.batch_execute(&sql))
            .await;
        if commit && self.savepoint.is_none() {
            result.map_err(commit_error)?;
        } else {
            result?;
        }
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

/// The SPI does not carry a table-generation token on a write. Keep the
/// first observed identity immutable per qualified name for this session.
#[derive(PartialEq, Eq)]
pub(crate) struct BrowseOrigin {
    relation: NativeRelation,
    key: PrimaryKey,
    key_index: Option<u32>,
    column_shape: String,
}

#[derive(Clone, PartialEq, Eq)]
struct TupleVersion {
    location: String,
    transaction: String,
}

impl TupleVersion {
    fn read(row: &tokio_postgres::Row, start: usize) -> Result<Self> {
        Ok(Self {
            location: get(row, start)?,
            transaction: get(row, start + 1)?,
        })
    }
}

/// Native row identities from the most recent trusted page, never sent over gRPC.
pub(crate) struct BrowseVersions {
    object: ObjectRef,
    rows: Vec<(RowKey, TupleVersion)>,
    ambiguous_keys: Vec<RowKey>,
}

impl BrowseVersions {
    fn renew(
        &mut self,
        changes: &[RowChange],
        report: &RowChangeReport,
        refreshed: &mut [Option<RefreshedRow>],
    ) {
        self.rows.retain(|(key, _)| {
            !report
                .results
                .iter()
                .any(|result| result.outcome.is_applied() && changes[result.index].key() == key)
        });
        let ambiguous = refreshed
            .iter()
            .flatten()
            .filter_map(|updated| {
                let retained = self.rows.iter().any(|(key, _)| key == &updated.key);
                let repeated = refreshed
                    .iter()
                    .flatten()
                    .filter(|other| other.key == updated.key)
                    .count()
                    > 1;
                (retained || repeated).then(|| updated.key.clone())
            })
            .collect::<Vec<_>>();
        self.rows.retain(|(key, _)| !ambiguous.contains(key));
        for key in ambiguous {
            if !self.ambiguous_keys.contains(&key) {
                self.ambiguous_keys.push(key);
            }
        }
        for entry in refreshed {
            let Some(updated) = entry.as_ref() else {
                continue;
            };
            if self.ambiguous_keys.contains(&updated.key) {
                // An untouched grid row may still display this key. The entire
                // page must be reread before either identity can be edited.
                *entry = None;
            } else {
                self.rows
                    .push((updated.key.clone(), updated.version.clone()));
            }
        }
    }
}

struct RefreshedRow {
    row: Row,
    size: usize,
    key: RowKey,
    version: TupleVersion,
}

fn stale_browse_row() -> Error {
    Error::not_found(
        ErrorCode::TABLE_DATA_ROW_DELETED,
        "A PostgreSQL browse row changed or no longer exists. Refresh the table before retrying the batch",
    )
}

fn stale_relation() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_STALE,
        "PostgreSQL table or schema changed since it was browsed",
    )
}

fn is_system_catalog(object: &ObjectRef) -> bool {
    matches!(
        object.qualified_name.schema.as_deref(),
        Some("pg_catalog" | "information_schema")
    )
}

fn lossless_key(value: &Value) -> bool {
    !matches!(
        value,
        Value::Null | Value::Unsupported { .. } | Value::Array(_)
    ) && !matches!(value, Value::Float(number) if number.is_nan())
}

fn permission_denied() -> Error {
    Error::new(
        ErrorCode::TABLE_DATA_PERMISSION_DENIED,
        sqarvo_common::ErrorCategory::PermissionDenied,
        "The current PostgreSQL role cannot perform this table operation",
    )
}

struct BrowseRows {
    columns: Vec<ColumnMeta>,
    rows: Vec<Row>,
    has_more: bool,
    next_page_token: Option<String>,
    keys_roundtrip: bool,
    versions: Vec<(RowKey, TupleVersion)>,
}

struct Table {
    sql: String,
    relation: NativeRelation,
    key: PrimaryKey,
    key_index: Option<u32>,
    key_roundtrips: bool,
    columns: Vec<DescribedColumn>,
    version_projection: Option<String>,
}

impl Table {
    fn origin(&self) -> BrowseOrigin {
        let structure = format!("{:?}", self.columns);
        BrowseOrigin {
            relation: self.relation.clone(),
            key: self.key.clone(),
            key_index: self.key_index,
            column_shape: sqarvo_driver_api::schema::hash(structure.as_bytes()),
        }
    }

    fn cursor_scope(&self, session: sqarvo_common::SessionId) -> String {
        let origin = self.origin();
        // Replacing a primary key can preserve the relation and storage OIDs.
        // Bind both its native index generation and the ordered key/column shape.
        let definition = sqarvo_driver_api::schema::hash(
            format!("{:?}:{}", origin.key, origin.column_shape).as_bytes(),
        );
        format!(
            "{session}:{}:{}:{}:{}:{definition}:",
            origin.relation.schema_oid,
            origin.relation.oid,
            origin.relation.storage_oid,
            origin.key_index.unwrap_or_default(),
        )
    }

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

    fn validate_change_key(&self, change: &RowChange) -> Result<()> {
        if !change.key().matches(&self.key)
            || !change.key().values.iter().all(lossless_key)
            || change.effective_expected_rows() != 1
        {
            return Err(invalid_change(
                "PostgreSQL changes require one complete non-null primary key",
            ));
        }
        Ok(())
    }

    fn version_projection(&self) -> Result<&str> {
        self.version_projection
            .as_deref()
            .ok_or_else(stale_relation)
    }

    fn key_from_projected_row(&self, row: &Row) -> Option<RowKey> {
        self.key
            .columns
            .iter()
            .map(|key_column| {
                let (_, cell) = self
                    .columns
                    .iter()
                    .zip(row)
                    .find(|(column, _)| column.column.name == key_column.name)?;
                (!cell.truncated && lossless_key(&cell.value)).then(|| cell.value.clone())
            })
            .collect::<Option<Vec<_>>>()
            .map(RowKey::new)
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

    fn continue_keyset(
        &self,
        object: &ObjectRef,
        cursor: &str,
        scope: &str,
        conditions: &mut Vec<String>,
        values: &mut Vec<Value>,
    ) -> Result<()> {
        let invalid = || {
            Error::invalid_argument(
                ErrorCode::TABLE_DATA_CURSOR_INVALID,
                "Invalid PostgreSQL table cursor",
            )
        };
        if cursor.len() > 128 * 1024 || !self.key_roundtrips {
            return Err(invalid());
        }
        let cursor = cursor.strip_prefix(scope).ok_or_else(invalid)?;
        let key = sqarvo_metadata::decode_table_cursor(cursor, object, self.key.len())?;
        conditions.push(format!(
            "({}) > ({})",
            self.key_sql().join(", "),
            placeholders(values.len() + 1, key.len()),
        ));
        values.extend(key);
        Ok(())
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
    async fn table_target(&self, object: &ObjectRef) -> Result<Table> {
        let (schema, name) = self.relation_scope(object)?;
        let relation = self.native_relation(object).await?;
        let qualified = format!("{}.{}", quote(schema), quote(name));
        let (key, key_index) = self.read_primary_key(relation.oid).await?;
        let columns = self.describe_relation(relation.oid).await?;
        let key_roundtrips = !key.is_empty()
            && key.columns.iter().all(|key_column| {
                use sqarvo_driver_api::ColumnType;
                columns.iter().any(|meta| {
                    meta.column.name == key_column.name
                        && matches!(
                            meta.column.column_type,
                            ColumnType::Boolean
                                | ColumnType::Integer { .. }
                                | ColumnType::Text { .. }
                                | ColumnType::Binary { .. }
                                | ColumnType::Uuid
                                | ColumnType::Decimal { .. }
                                | ColumnType::Float { .. }
                                | ColumnType::Date
                                | ColumnType::DateTime
                                | ColumnType::Timestamp { .. }
                        )
                })
            });
        let sql = if relation.kind == "r" {
            format!("ONLY {qualified}")
        } else {
            qualified
        };
        Ok(Table {
            sql,
            relation,
            key,
            key_index,
            key_roundtrips,
            columns,
            version_projection: None,
        })
    }

    async fn verify_target(&self, object: &ObjectRef, table: &Table) -> Result<()> {
        // Re-read the column and key shape too. Same-OID ALTER TABLE can
        // leave the existing key values meaningful for a different key.
        if self.table_target(object).await?.origin() != table.origin() {
            return Err(stale_relation());
        }
        Ok(())
    }

    async fn pin_write_target(
        &self,
        object: &ObjectRef,
        state: &State,
        guard: Option<&sqarvo_driver_api::QueryWriteGuard>,
    ) -> Result<(Table, String)> {
        if is_system_catalog(object) {
            return Err(read_only_object());
        }
        query_edit::ensure_write_isolation(self).await?;
        let mut table = self.table_target(object).await?;
        if table.relation.kind != "r" {
            return Err(read_only_object());
        }
        if table.key.is_empty() {
            return Err(no_primary_key());
        }
        if !table.key_roundtrips {
            return Err(read_only_object());
        }
        if let Some(guard) = guard {
            query_edit::validate_object(object, guard)?;
        } else {
            let Some(origin) = state.browse_origins.get(&object.qualified_name) else {
                return Err(Error::failed_precondition(
                    ErrorCode::TABLE_DATA_READ_ONLY,
                    "Browse this PostgreSQL table before writing",
                ));
            };
            if *origin != table.origin() {
                return Err(stale_relation());
            }
        }

        // A qualified name is resolved anew at Parse. A native temporary
        // view pins the proven source OID even if its schema is renamed.
        let view_name = format!("sqarvo_write_{}", Uuid::new_v4().simple());
        let view = format!("pg_temp.{}", quote(&view_name));
        let location = quote(&format!("{view_name}_tid"));
        let transaction = quote(&format!("{view_name}_xid"));
        let sql = format!(
            "CREATE TEMP VIEW {view} WITH (security_invoker = true) AS
             SELECT *, ctid::pg_catalog.text AS {location}, xmin::pg_catalog.text AS {transaction} FROM {}",
            table.sql
        );
        self.bounded(self.client.batch_execute(&sql)).await?;
        let dependencies = self
            .bounded(self.client.query(
                "SELECT DISTINCT d.refobjid FROM pg_catalog.pg_rewrite r
             JOIN pg_catalog.pg_class v ON v.oid = r.ev_class
             JOIN pg_catalog.pg_depend d ON d.objid = r.oid
             WHERE v.relnamespace = pg_catalog.pg_my_temp_schema() AND v.relname = $1
               AND r.rulename = '_RETURN'
               AND d.classid = 'pg_catalog.pg_rewrite'::pg_catalog.regclass
               AND d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
               AND d.refobjid <> v.oid LIMIT 2",
                &[&view_name],
            ))
            .await?;
        if dependencies.len() != 1 || get::<u32>(&dependencies[0], 0)? != table.relation.oid {
            return Err(stale_relation());
        }
        // Block concurrent changes to triggers, rules and referential actions while
        // evaluating their effects and throughout the batch that relies on this check.
        self.bounded(
            self.client
                .batch_execute(&format!("LOCK TABLE {view} IN ROW EXCLUSIVE MODE")),
        )
        .await?;
        self.verify_target(object, &table).await?;
        if !self
            .bounded(query_edit::grid_write_safe(self, table.relation.oid))
            .await?
        {
            return Err(query_edit::grid_write_side_effects());
        }
        if let Some(guard) = guard {
            query_edit::lock_pinned(self, &view).await?;
            query_edit::verify_pinned(self, guard, table.relation.oid).await?;
        }
        table.sql.clone_from(&view);
        table.version_projection = Some(format!("{location}, {transaction}"));
        Ok((table, view))
    }

    async fn finish_target(&self, object: &ObjectRef, table: &Table, view: &str) -> Result<()> {
        self.verify_target(object, table).await?;
        self.bounded(self.client.batch_execute(&format!("DROP VIEW {view}")))
            .await
    }

    async fn browse_read_only(
        &self,
        table: &Table,
        trusted_origin: bool,
        outer: bool,
    ) -> Result<Option<ReadOnlyReason>> {
        let status = self
            .bounded(self.client.query_one(
                "SELECT pg_catalog.current_setting('transaction_read_only') = 'on',
                    pg_catalog.has_table_privilege($1::pg_catalog.oid, 'UPDATE')
                    AND pg_catalog.has_table_privilege($1::pg_catalog.oid, 'DELETE')
                    AND pg_catalog.has_database_privilege(pg_catalog.current_database(), 'TEMP')
                    AND pg_catalog.current_setting('transaction_isolation') = 'read committed'",
                &[&table.relation.oid],
            ))
            .await?;
        Ok(if get::<bool>(&status, 0)? {
            Some(ReadOnlyReason::ConnectionReadOnly)
        } else if table.key.is_empty() {
            Some(ReadOnlyReason::NoPrimaryKey)
        } else if table.relation.kind != "r"
            || !table.key_roundtrips
            || !trusted_origin
            || !get::<bool>(&status, 1)?
            || !self
                .optional_grid_write_probe(table.relation.oid, outer)
                .await?
        {
            Some(ReadOnlyReason::DriverUnsupported)
        } else {
            None
        })
    }

    // Browsing still succeeds when a database role cannot inspect the optional
    // catalogs needed to prove editability. Isolate that error from an open transaction.
    async fn optional_grid_write_probe(&self, oid: u32, outer: bool) -> Result<bool> {
        let scope = if outer {
            Some(WriteScope::open(self, true, false).await?)
        } else {
            None
        };
        let result = self.bounded(query_edit::grid_write_safe(self, oid)).await;
        if let Some(scope) = scope {
            scope.finish(result.is_ok()).await?;
        }
        match result {
            Err(error) if error.category() == ErrorCategory::PermissionDenied => Ok(false),
            result => result,
        }
    }

    async fn check_write_permission(
        &self,
        table: &Table,
        operation: &str,
        columns: &[String],
    ) -> Result<()> {
        let record = self.bounded(self.client.query_one(
            "SELECT CASE WHEN pg_catalog.cardinality($3::pg_catalog.text[]) = 0
                THEN pg_catalog.has_table_privilege($1::pg_catalog.oid, $2)
                ELSE NOT EXISTS (
                    SELECT 1 FROM pg_catalog.unnest($3) AS requested(name)
                    WHERE NOT pg_catalog.has_column_privilege($1::pg_catalog.oid, requested.name, $2)
                ) END",
            &[&table.relation.oid, &operation, &columns],
        )).await?;
        if !get::<bool>(&record, 0)? {
            return Err(permission_denied());
        }
        Ok(())
    }

    async fn table_page_rows(
        &self,
        sql: &str,
        values: &[Value],
        page_rows: usize,
        expected_oid: Option<u32>,
    ) -> Result<(Vec<ColumnMeta>, Vec<(Row, Option<TupleVersion>)>, bool)> {
        let statement = self.bounded(self.client.prepare(sql)).await?;
        let system_columns = if expected_oid.is_some() { 3 } else { 0 };
        let data_len = statement
            .columns()
            .len()
            .checked_sub(system_columns)
            .ok_or_else(stale_relation)?;
        if let Some(oid) = expected_oid
            && statement.columns()[..=data_len]
                .iter()
                .any(|column| column.table_oid() != Some(oid))
        {
            return Err(stale_relation());
        }
        let params = bind(&statement, values)?;
        let mut result_columns = columns(&statement);
        result_columns.truncate(data_len);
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
                    let version = if let Some(oid) = expected_oid {
                        match get::<u32>(&native, data_len) {
                            Ok(actual) if actual == oid => {}
                            Ok(_) => return Ok(Err(stale_relation())),
                            Err(error) => return Ok(Err(error)),
                        }
                        match TupleVersion::read(&native, data_len + 1) {
                            Ok(version) => Some(version),
                            Err(error) => return Ok(Err(error)),
                        }
                    } else {
                        None
                    };
                    let (mut row, size) = match decode_row(&native) {
                        Ok(row) => row,
                        Err(error) => return Ok(Err(error)),
                    };
                    if bytes + size > PAGE_BYTES {
                        return Ok(Ok((output, true)));
                    }
                    row.truncate(data_len);
                    bytes += size;
                    output.push((row, version));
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
    ) -> Result<BrowseRows> {
        let order = table.order(options)?;
        let order_by = if order.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", order.join(", "))
        };
        let limit = page.effective_page_size();
        let offset = i64::try_from(options.offset_or_zero())
            .map_err(|_| invalid_scope("PostgreSQL offset exceeds its native range"))?;
        let projection = if table.relation.kind == "r" {
            "*, tableoid, ctid::pg_catalog.text, xmin::pg_catalog.text"
        } else {
            "*"
        };
        let sql = format!(
            "SELECT {projection} FROM {}{}{order_by} LIMIT {} OFFSET {offset}",
            table.sql,
            predicate(conditions),
            limit + 1
        );
        let (mut columns, versioned, has_more) = self
            .table_page_rows(
                &sql,
                values,
                limit as usize,
                (table.relation.kind == "r").then_some(table.relation.oid),
            )
            .await?;
        for column in &mut columns {
            if let Some(known) = table
                .columns
                .iter()
                .find(|meta| meta.column.name == column.name)
            {
                *column = known.column.clone();
            }
        }
        let key_indices = table
            .key
            .columns
            .iter()
            .map(|pk| {
                columns
                    .iter()
                    .position(|column| column.name == pk.name)
                    .ok_or_else(|| Error::internal("PostgreSQL primary key column is missing"))
            })
            .collect::<Result<Vec<_>>>()?;
        let (rows, versions): (Vec<Row>, Vec<Option<TupleVersion>>) = versioned.into_iter().unzip();
        let versions = rows
            .iter()
            .zip(versions)
            .map(|(row, version)| Some((table.key_from_projected_row(row)?, version?)))
            .collect::<Option<Vec<_>>>();
        let keys_roundtrip = table.key_roundtrips && versions.is_some();
        let next_page_token =
            if let Some(last) = rows.last().filter(|_| has_more && keyset && keys_roundtrip) {
                let key = key_indices
                    .iter()
                    .map(|&index| last[index].value.clone())
                    .collect::<Vec<_>>();
                Some(sqarvo_metadata::encode_table_cursor(object, &key)?)
            } else {
                None
            };
        Ok(BrowseRows {
            columns,
            rows,
            has_more,
            next_page_token,
            keys_roundtrip,
            versions: versions.unwrap_or_default(),
        })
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

    async fn lock_browse_changes(
        &self,
        table: &Table,
        snapshot: &BrowseVersions,
        changes: &[RowChange],
        cancel: &RowChangeCancel,
    ) -> Result<()> {
        let projection = table.version_projection()?;
        let predicate = query_edit::key_predicate(&table.key, 0);
        let sql = format!(
            "SELECT {projection} FROM {} WHERE {predicate} FOR UPDATE",
            table.sql
        );
        let statement = self.bounded(self.client.prepare(&sql)).await?;
        let mut locked_keys = Vec::with_capacity(changes.len());
        for change in changes {
            if cancel.is_cancelled() {
                break;
            }
            table.validate_change_key(change)?;
            let params = bind(&statement, &change.key().values)?;
            let native = self
                .bounded(self.client.query_opt(&statement, &refs(&params)))
                .await?;
            let version = TupleVersion::read(&native.ok_or_else(stale_browse_row)?, 0)?;
            let key = change.key();
            if !snapshot
                .rows
                .iter()
                .any(|(original_key, original_version)| {
                    original_key == key && *original_version == version
                })
            {
                return Err(stale_browse_row());
            }
            if locked_keys.contains(&key) {
                return Err(invalid_change(
                    "A browse edit batch cannot change the same row twice",
                ));
            }
            locked_keys.push(key);
        }
        Ok(())
    }

    async fn change_one(
        &self,
        table: &Table,
        change: &RowChange,
        guarded: bool,
    ) -> Result<(u64, Option<RefreshedRow>)> {
        table.validate_change_key(change)?;
        let mut values = Vec::new();
        let prefix = match change {
            RowChange::Update { changes, .. } => {
                if changes.is_empty() || changes.len() > table.columns.len() {
                    return Err(invalid_change("Invalid PostgreSQL update column count"));
                }
                let names = changes
                    .iter()
                    .map(|change| change.column.clone())
                    .collect::<Vec<_>>();
                for name in &names {
                    table.column(name)?;
                }
                self.check_write_permission(table, "UPDATE", &names).await?;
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
            RowChange::Delete { .. } => {
                self.check_write_permission(table, "DELETE", &[]).await?;
                format!("DELETE FROM {}", table.sql)
            }
        };
        let predicates = query_edit::key_predicate(&table.key, values.len());
        values.extend(change.key().values.iter().cloned());
        let returns_row = !guarded && matches!(change, RowChange::Update { .. });
        let sql = if returns_row {
            let projection = table
                .columns
                .iter()
                .map(|column| quote(&column.column.name))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{prefix} WHERE {predicates} RETURNING {projection}, {}",
                table.version_projection()?
            )
        } else {
            format!("{prefix} WHERE {predicates}")
        };
        let statement = self.bounded(self.client.prepare(&sql)).await?;
        let params = bind(&statement, &values)?;
        if returns_row {
            let native = self
                .bounded(self.client.query_opt(&statement, &refs(&params)))
                .await?;
            let affected = u64::from(native.is_some());
            // A committed edit with an unrepresentable row must still be reported as applied.
            // The caller discards the old key when it receives no complete replacement.
            let refreshed = native.as_ref().and_then(|native| {
                let mut decoded = decode_row(native).ok()?;
                decoded.0.truncate(table.columns.len());
                let (row, size) = decoded;
                if row.iter().any(|cell| cell.truncated) {
                    return None;
                }
                let key = table.key_from_projected_row(&row)?;
                let version = TupleVersion::read(native, table.columns.len()).ok()?;
                Some(RefreshedRow {
                    row,
                    size,
                    key,
                    version,
                })
            });
            Ok((affected, refreshed))
        } else {
            let affected = self
                .bounded(self.client.execute(&statement, &refs(&params)))
                .await?;
            Ok((affected, None))
        }
    }

    async fn insert_one(
        &self,
        table: &Table,
        row: &sqarvo_driver_api::InsertRow,
    ) -> Result<Option<RowKey>> {
        // INSERT never targets descendants; PostgreSQL doesn't accept ONLY in INSERT.
        let target = table.sql.trim_start_matches("ONLY ");
        let requested = row
            .values
            .iter()
            .map(|value| value.column.clone())
            .collect::<Vec<_>>();
        for name in &requested {
            table.column(name)?;
        }
        self.check_write_permission(table, "INSERT", &requested)
            .await?;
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
        if cells
            .iter()
            .any(|cell| cell.truncated || !lossless_key(&cell.value))
        {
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

fn remember_origin(state: &mut State, object: &ObjectRef, table: &Table) -> bool {
    let origin = table.origin();
    if let Some(prior) = state.browse_origins.get(&object.qualified_name) {
        *prior == origin
    } else if state.browse_origins.len() < MAX_BROWSE_ORIGINS
        && table.relation.kind == "r"
        && table.key_roundtrips
    {
        state
            .browse_origins
            .insert(object.qualified_name.clone(), origin);
        true
    } else {
        false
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

    fn requires_browse_edit_proof(&self) -> bool {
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
        let mut state = self.idle().await?;
        let table = self.table_target(object).await?;
        let cursor_scope = table.cursor_scope(self.id);
        let (mut conditions, mut values) = table.filters(options)?;
        let base_predicate = predicate(&conditions);
        let base_value_count = values.len();
        if let Some(cursor) = cursor {
            table.continue_keyset(object, cursor, &cursor_scope, &mut conditions, &mut values)?;
        }
        let BrowseRows {
            columns,
            rows,
            has_more,
            next_page_token,
            keys_roundtrip,
            versions,
        } = self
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
        self.verify_target(object, &table).await?;
        let reason = if is_system_catalog(object) {
            state.browse_versions = None;
            Some(ReadOnlyReason::DriverUnsupported)
        } else {
            let trusted = remember_origin(&mut state, object, &table);
            let reason = self
                .browse_read_only(&table, trusted && keys_roundtrip, state.in_transaction())
                .await?;
            state.browse_versions = (trusted && keys_roundtrip).then(|| BrowseVersions {
                object: object.clone(),
                rows: versions,
                ambiguous_keys: Vec::new(),
            });
            reason
        };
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
        self.apply_browse_row_changes(request, cancel)
            .await
            .map(|(report, _)| report)
    }

    async fn apply_browse_row_changes(
        &self,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<(RowChangeReport, Vec<Option<Row>>)> {
        let guard = request.query_guard.as_ref();
        let changes = request.effective_changes();
        if let Some(guard) = guard {
            query_edit::validate_object(&request.object, guard)?;
            guard.validate(changes)?;
        }
        let mut state = self.idle().await?;
        let scope = WriteScope::open(self, state.in_transaction(), false).await?;
        let result = async {
            let (table, view) = self
                .pin_write_target(&request.object, &state, guard)
                .await?;
            let mut report = RowChangeReport {
                deferred: request.deferred_changes(),
                ..Default::default()
            };
            // A failed target check cancels the entire browse batch before any
            // statement changes a key that its retained draft may subsequently reuse.
            if guard.is_none() && !changes.is_empty() {
                let snapshot = state
                    .browse_versions
                    .as_ref()
                    .filter(|snapshot| snapshot.object == request.object)
                    .ok_or_else(stale_browse_row)?;
                self.lock_browse_changes(&table, snapshot, changes, cancel)
                    .await?;
            }
            let mut refreshed = Vec::new();
            let mut return_budget = PAGE_BYTES;
            for (index, change) in changes.iter().enumerate() {
                if cancel.is_cancelled() {
                    report.cancelled = true;
                    report.executed_changes = report.results.len();
                    report.results.clear();
                    refreshed.clear();
                    break;
                }
                if let Some(guard) = guard
                    && let Some(outcome) = query_edit::compare_original(
                        self,
                        &table.sql,
                        &table.key,
                        change.key(),
                        &guard.originals[index],
                    )
                    .await?
                {
                    report.results.push(RowChangeResult { index, outcome });
                    refreshed.push(None);
                    continue;
                }
                let (affected, row) = self.change_one(&table, change, guard.is_some()).await?;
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
                refreshed.push(row.and_then(|row| {
                    return_budget = return_budget.checked_sub(row.size)?;
                    Some(row)
                }));
            }
            if let Some(guard) = guard {
                query_edit::verify_pinned(self, guard, table.relation.oid).await?;
            }
            self.finish_target(&request.object, &table, &view).await?;
            Ok((report, refreshed))
        }
        .await;
        scope
            .finish(result.as_ref().is_ok_and(|(report, _)| !report.cancelled))
            .await?;
        let (report, mut refreshed) = result?;
        if guard.is_none()
            && !report.cancelled
            && let Some(snapshot) = state.browse_versions.as_mut()
        {
            snapshot.renew(changes, &report, &mut refreshed);
        }
        Ok((
            report,
            refreshed
                .into_iter()
                .map(|row| row.map(|row| row.row))
                .collect(),
        ))
    }

    async fn insert_rows(&self, request: InsertRowsRequest) -> Result<InsertReport> {
        request.validate()?;
        let guard = request.query_guard.as_ref();
        if let Some(guard) = guard {
            query_edit::validate_object(&request.object, guard)?;
            for row in request.effective_rows() {
                guard.validate_columns(&row.values)?;
            }
        }
        let state = self.idle().await?;
        let batch = WriteScope::open(self, state.in_transaction(), false).await?;
        let result = async {
            let (table, view) = self
                .pin_write_target(&request.object, &state, guard)
                .await?;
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
            if let Some(guard) = guard {
                query_edit::verify_pinned(self, guard, table.relation.oid).await?;
            }
            if report.has_failures() {
                report.rolled_back = true;
                for row in &mut report.results {
                    row.key = None;
                }
            }
            self.finish_target(&request.object, &table, &view).await?;
            Ok(report)
        }
        .await;
        batch
            .finish(result.as_ref().is_ok_and(|report| !report.rolled_back))
            .await?;
        result
    }
}
