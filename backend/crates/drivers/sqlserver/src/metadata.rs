//! Database, schema and table metadata read from SQL Server catalog views.

use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCode, QueryId, Result, SessionId};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::metadata::{
    DescribedColumn, ForeignKey, ForeignKeyColumn, IndexDetail, IndexPart, MetadataRead,
};
use sqarvo_driver_api::{
    Cell, ColumnDefault, ColumnMeta, Ddl, DriverSession, MetadataProvider, NameMatch, ObjectFilter,
    ObjectKind, ObjectNode, ObjectRef, Page, PageRequest, PrimaryKey, PrimaryKeyColumn,
    QualifiedName, Row, Value,
};

use crate::native::{Operation, closed, invalid, limit, unsupported};
use crate::result::column_type;
use crate::session::Session;
use crate::worker::{Worker, as_text, identifier, int, unexpected};

const NAME_ORDER: &str = "Latin1_General_100_BIN2";

fn read_metadata(
    worker: &Worker<'_>,
    op: &Operation,
    sql: &str,
    params: Vec<Value>,
    max_rows: usize,
) -> Result<Vec<Row>> {
    worker.read_internal(op, &unlimited_rows_batch(sql, &params)?, params, max_rows)
}

pub(super) fn unlimited_rows_batch(sql: &str, values: &[Value]) -> Result<String> {
    // SQL Server restores SET options after sp_executesql. Scope ROWCOUNT to this
    // batch so pagination is complete and the caller's setting remains intact.
    let body = sql.replace('\'', "''");
    let mut batch = format!("EXEC sys.sp_executesql N'SET NOCOUNT ON; SET ROWCOUNT 0; {body}'");
    if !values.is_empty() {
        let types = values
            .iter()
            .zip(1..)
            .map(|(value, position)| {
                let sql_type = match value {
                    Value::Bool(_) => "bit",
                    Value::Int(_) => "bigint",
                    Value::UInt(_) => "decimal(20,0)",
                    Value::Float(_) => "float",
                    Value::Decimal(value) if value.scale() <= 38 => {
                        return Ok(format!("@p{position} decimal(38,{})", value.scale()));
                    }
                    Value::Decimal(_) => {
                        return Err(invalid("SQL Server decimal precision exceeds 38"));
                    }
                    Value::Text(text) if text.encode_utf16().count() <= 4000 => "nvarchar(4000)",
                    Value::Text(_) | Value::Json(_) => "nvarchar(max)",
                    Value::Bytes(_) => "varbinary(max)",
                    Value::Date(_)
                    | Value::Time(_)
                    | Value::DateTime(_)
                    | Value::Timestamp(_)
                    | Value::Uuid(_) => "nvarchar(4000)",
                    _ => return Err(unexpected()),
                };
                Ok(format!("@p{position} {sql_type}"))
            })
            .collect::<Result<Vec<_>>>()?;
        write!(batch, ", N'{}'", types.join(", ")).map_err(|_| unexpected())?;
        batch.push_str(&", ?".repeat(values.len()));
    }
    Ok(batch)
}

fn read_id() -> QueryCancellation {
    QueryCancellation::new(QueryId::new())
}

fn missing() -> Error {
    Error::not_found(
        ErrorCode::METADATA_OBJECT_NOT_FOUND,
        "SQL Server object is not visible or does not exist",
    )
}

fn check_session(session: SessionId, object: &ObjectRef) -> Result<()> {
    if object.session_id == session {
        Ok(())
    } else {
        Err(invalid("SQL Server object belongs to a different session"))
    }
}

#[derive(Clone)]
pub(super) struct Target {
    pub catalog: Option<String>,
    pub schema: String,
    pub name: String,
    kind: ObjectKind,
}

impl Target {
    pub fn new(session: SessionId, object: &ObjectRef) -> Result<Self> {
        check_session(session, object)?;
        if !matches!(
            object.kind,
            ObjectKind::Table
                | ObjectKind::View
                | ObjectKind::Procedure
                | ObjectKind::Function
                | ObjectKind::Trigger
        ) {
            return Err(unsupported(
                "SQL Server metadata is unavailable for this object kind",
            ));
        }
        let target = Self {
            catalog: object.qualified_name.catalog.clone(),
            schema: object
                .qualified_name
                .schema
                .clone()
                .ok_or_else(|| invalid("SQL Server object must include its schema"))?,
            name: object.qualified_name.name.clone(),
            kind: object.kind.clone(),
        };
        identifier(&target.schema)?;
        identifier(&target.name)?;
        target.sys()?;
        Ok(target)
    }

    pub fn sys(&self) -> Result<String> {
        system_schema(self.catalog.as_deref())
    }

    pub fn qualified_sql(&self) -> Result<String> {
        let catalog = if let Some(catalog) = &self.catalog {
            format!("{}.", identifier(catalog)?)
        } else {
            String::new()
        };
        Ok(format!(
            "{catalog}{}.{}",
            identifier(&self.schema)?,
            identifier(&self.name)?
        ))
    }

    fn params(&self) -> Vec<Value> {
        vec![
            Value::Text(self.schema.clone()),
            Value::Text(self.name.clone()),
        ]
    }

    fn kind_predicate(&self) -> &'static str {
        match self.kind {
            ObjectKind::Table => "o.type = 'U'",
            ObjectKind::View => "o.type = 'V'",
            ObjectKind::Procedure => "o.type IN ('P', 'PC')",
            ObjectKind::Function => "o.type IN ('FN', 'IF', 'TF', 'FS', 'FT')",
            ObjectKind::Trigger => "o.type IN ('TR', 'TA')",
            _ => "1 = 0",
        }
    }

    pub fn id(&self, worker: &Worker<'_>, op: &Operation) -> Result<i64> {
        let sys = self.sys()?;
        let predicate = self.kind_predicate();
        let sql = format!("SELECT o.object_id FROM {sys}.objects o JOIN {sys}.schemas s ON s.schema_id = o.schema_id
            WHERE s.name = @p1 AND o.name = @p2 AND {predicate}");
        let rows = read_metadata(worker, op, &sql, self.params(), 1)?;
        let Some(cell) = rows.first().and_then(|row| row.first()) else {
            return Err(missing());
        };
        int(&cell.value)
    }
}

fn system_schema(catalog: Option<&str>) -> Result<String> {
    catalog.map_or_else(
        || Ok("sys".to_owned()),
        |catalog| Ok(format!("{}.sys", identifier(catalog)?)),
    )
}

fn text(cell: &Cell) -> Result<&str> {
    if cell.truncated {
        return Err(limit());
    }
    as_text(&cell.value)
}

fn optional_text(cell: &Cell) -> Result<Option<String>> {
    if cell.is_null() {
        Ok(None)
    } else {
        text(cell).map(|text| Some(text.to_owned()))
    }
}

fn flag(cell: &Cell) -> Result<bool> {
    if let Value::Bool(flag) = cell.value {
        Ok(flag)
    } else {
        Err(unexpected())
    }
}

fn page_key(session: SessionId, parent: Option<&ObjectRef>, filter: &ObjectFilter) -> u64 {
    let mut hash = DefaultHasher::new();
    session.hash(&mut hash);
    parent.map(|p| (&p.qualified_name, &p.kind)).hash(&mut hash);
    filter.fingerprint_input().hash(&mut hash);
    hash.finish()
}

fn resume(token: Option<&str>, key: u64) -> Result<Option<&str>> {
    let Some(token) = token else {
        return Ok(None);
    };
    let key = format!("s1:{key:016x}:");
    let value = token
        .strip_prefix(&key)
        .ok_or_else(|| invalid("Invalid SQL Server metadata continuation"))?;
    identifier(value)?;
    Ok(Some(value))
}

struct List {
    from: String,
    predicates: Vec<String>,
    parameters: Vec<Value>,
    catalog: Option<String>,
    schema: Option<String>,
    kind_sql: &'static str,
    kinds: Vec<(ObjectKind, &'static str)>,
}

impl List {
    fn new(parent: Option<ObjectRef>) -> Result<Self> {
        let mut list = Self {
            from: String::new(),
            predicates: Vec::new(),
            parameters: Vec::new(),
            catalog: None,
            schema: None,
            kind_sql: "",
            kinds: Vec::new(),
        };
        match parent {
            None => {
                list.from = "sys.databases n".into();
                list.predicates
                    .push("n.state = 0 AND HAS_DBACCESS(n.name) = 1".into());
                list.kind_sql = "'catalog'";
                list.kinds = vec![(ObjectKind::Catalog, "1 = 1")];
            }
            Some(parent) if parent.kind == ObjectKind::Catalog => {
                let db = parent.qualified_name.name;
                if parent.qualified_name.schema.is_some()
                    || parent
                        .qualified_name
                        .catalog
                        .as_ref()
                        .is_some_and(|name| name != &db)
                {
                    return Err(invalid("Invalid SQL Server database reference"));
                }
                list.from = format!("{}.schemas n", system_schema(Some(&db))?);
                list.catalog = Some(db);
                list.kind_sql = "'schema'";
                list.kinds = vec![(ObjectKind::Schema, "1 = 1")];
            }
            Some(parent) if parent.kind == ObjectKind::Schema => {
                let name = parent.qualified_name.name;
                identifier(&name)?;
                if parent
                    .qualified_name
                    .schema
                    .as_ref()
                    .is_some_and(|schema| schema != &name)
                {
                    return Err(invalid("Invalid SQL Server schema reference"));
                }
                let catalog = parent
                    .qualified_name
                    .catalog
                    .ok_or_else(|| invalid("SQL Server schema requires its database"))?;
                let sys = system_schema(Some(&catalog))?;
                list.from =
                    format!("{sys}.objects n JOIN {sys}.schemas s ON n.schema_id = s.schema_id");
                list.predicates
                    .push("s.name = @p1 AND n.is_ms_shipped = 0".into());
                list.parameters.push(Value::Text(name.clone()));
                list.catalog = Some(catalog);
                list.schema = Some(name);
                list.kind_sql = "CASE WHEN n.type = 'U' THEN 'table' WHEN n.type = 'V' THEN 'view'
                    WHEN n.type IN ('P','PC') THEN 'procedure' ELSE 'function' END";
                list.kinds = vec![
                    (ObjectKind::Table, "n.type = 'U'"),
                    (ObjectKind::View, "n.type = 'V'"),
                    (ObjectKind::Procedure, "n.type IN ('P','PC')"),
                    (ObjectKind::Function, "n.type IN ('FN','IF','TF','FS','FT')"),
                ];
            }
            Some(_) => {
                return Err(unsupported(
                    "SQL Server child listing is available for databases and schemas",
                ));
            }
        }
        Ok(list)
    }

    fn read(
        mut self,
        worker: &Worker<'_>,
        op: &Operation,
        filter: &ObjectFilter,
        page: &PageRequest,
        key: u64,
    ) -> Result<Page<ObjectNode>> {
        let size = page.effective_page_size();
        let kind_conditions: Vec<_> = self
            .kinds
            .iter()
            .filter(|(kind, _)| filter.kinds.is_empty() || filter.kinds.contains(kind))
            .map(|(_, clause)| *clause)
            .collect();
        self.predicates.push(if kind_conditions.is_empty() {
            "1 = 0".to_owned()
        } else {
            format!("({})", kind_conditions.join(" OR "))
        });
        if let Some(name) = &filter.name {
            self.parameters.push(Value::Text(name.value().to_owned()));
            let position = self.parameters.len();
            self.predicates.push(match name {
                NameMatch::Contains(_) => format!("CHARINDEX(@p{position}, n.name) > 0"),
                NameMatch::Exact(_) => format!("n.name = @p{position}"),
            });
        }
        if let Some(last) = resume(page.page_token.as_deref(), key)? {
            self.parameters.push(Value::Text(last.to_owned()));
            self.predicates.push(format!(
                "n.name COLLATE {NAME_ORDER} > @p{}",
                self.parameters.len()
            ));
        }
        let sql = format!(
            "SELECT TOP ({}) n.name, {} FROM {} WHERE {} ORDER BY n.name COLLATE {NAME_ORDER}",
            size + 1,
            self.kind_sql,
            self.from,
            self.predicates.join(" AND "),
        );
        let rows = read_metadata(worker, op, &sql, self.parameters, size as usize + 1)?;
        let more = rows.len() > size as usize;
        let items: Vec<_> = rows
            .iter()
            .take(size as usize)
            .map(|row| {
                let [name, kind] = row.as_slice() else {
                    return Err(unexpected());
                };
                let name = text(name)?.to_owned();
                let kind = match text(kind)? {
                    "catalog" => ObjectKind::Catalog,
                    "schema" => ObjectKind::Schema,
                    "table" => ObjectKind::Table,
                    "view" => ObjectKind::View,
                    "procedure" => ObjectKind::Procedure,
                    "function" => ObjectKind::Function,
                    _ => return Err(unexpected()),
                };
                let has_children = matches!(kind, ObjectKind::Catalog | ObjectKind::Schema);
                Ok(ObjectNode {
                    qualified_name: QualifiedName::new(
                        self.catalog.clone(),
                        self.schema.clone(),
                        &name,
                    ),
                    kind,
                    display_name: name,
                    has_children,
                    comment: None,
                    list_metadata: None,
                })
            })
            .collect::<Result<_>>()?;
        let next_page_token = items
            .last()
            .filter(|_| more)
            .map(|item| format!("s1:{key:016x}:{}", item.qualified_name.name));
        Ok(Page {
            items,
            next_page_token,
            truncated: page.page_size > size,
        })
    }
}

pub(super) fn primary_key(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
    id: i64,
) -> Result<PrimaryKey> {
    let sys = target.sys()?;
    let sql = format!("SELECT c.name, ic.key_ordinal FROM {sys}.indexes i
        JOIN {sys}.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
        JOIN {sys}.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
        WHERE i.object_id = @p1 AND i.is_primary_key = 1 AND ic.key_ordinal > 0 ORDER BY ic.key_ordinal");
    let rows = read_metadata(worker, op, &sql, vec![Value::Int(id)], 32)?;
    let columns = rows
        .iter()
        .map(|row| {
            let [name, position] = row.as_slice() else {
                return Err(unexpected());
            };
            Ok(PrimaryKeyColumn {
                name: text(name)?.to_owned(),
                position: u32::try_from(int(&position.value)?).map_err(|_| unexpected())?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(PrimaryKey::new(columns))
}

pub(super) fn describe(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
    id: i64,
) -> Result<Vec<DescribedColumn>> {
    let sys = target.sys()?;
    let sql = format!("SELECT c.name, c.column_id, t.name, COALESCE(bt.name,t.name), c.max_length,
           c.precision, c.scale, c.is_nullable, c.collation_name, dc.definition,
           c.is_identity, c.is_computed, cc.definition
        FROM {sys}.columns c JOIN {sys}.types t ON t.user_type_id = c.user_type_id
        LEFT JOIN {sys}.types bt ON bt.user_type_id = c.system_type_id
        LEFT JOIN {sys}.default_constraints dc ON dc.object_id = c.default_object_id
        LEFT JOIN {sys}.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id
        WHERE c.object_id = @p1 ORDER BY c.column_id");
    read_metadata(worker, op, &sql, vec![Value::Int(id)], 256)?
        .iter()
        .map(|row| {
            let [
                name,
                ordinal,
                original,
                base,
                length,
                precision,
                scale,
                nullable,
                collation,
                default,
                identity,
                generated,
                expression,
            ] = row.as_slice()
            else {
                return Err(unexpected());
            };
            let original = text(original)?;
            let base = text(base)?;
            let raw_length = u32::try_from(int(&length.value)?).ok();
            let size = match base {
                "nchar" | "nvarchar" => raw_length.map(|length| length / 2),
                "decimal" | "numeric" => u32::try_from(int(&precision.value)?).ok(),
                _ => raw_length,
            };
            let scale = i32::try_from(int(&scale.value)?).map_err(|_| unexpected())?;
            Ok(DescribedColumn {
                column: ColumnMeta {
                    name: text(name)?.to_owned(),
                    ordinal: u32::try_from(int(&ordinal.value)?).map_err(|_| unexpected())?,
                    column_type: column_type(base, size, scale),
                    nullable: flag(nullable)?,
                    original_type_name: Some(original.to_owned()),
                    default_value: optional_text(default)?
                        .map_or(ColumnDefault::Unspecified, ColumnDefault::Expression),
                    character_set: matches!(base, "nchar" | "nvarchar" | "ntext")
                        .then(|| "UTF-16".to_owned()),
                    collation: optional_text(collation)?,
                },
                identity: flag(identity)?.then_some("identity"),
                comment: None,
                generated: Some(flag(generated)?),
                generation_expression: optional_text(expression)?,
            })
        })
        .collect()
}

#[async_trait]
impl MetadataProvider for Session {
    async fn list_children(
        &self,
        parent: Option<ObjectRef>,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_filtered(parent, &ObjectFilter::none(), page)
            .await
    }

    async fn list_children_filtered(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_for_read(parent, filter, page, &read_id())
            .await
    }

    async fn list_children_for_read(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
        read: &MetadataRead,
    ) -> Result<Page<ObjectNode>> {
        if let Some(parent) = &parent {
            check_session(self.session_id(), parent)?;
        }
        filter.validate()?;
        let key = page_key(self.session_id(), parent.as_ref(), filter);
        let list = List::new(parent)?;
        let filter = filter.clone();
        let page = page.clone();
        self.auxiliary(
            read.clone(),
            move |worker, op| list.read(worker, op, &filter, &page, key),
            closed,
        )?
        .await
    }

    async fn columns(&self, object: &ObjectRef) -> Result<Vec<ColumnMeta>> {
        Ok(self
            .describe_columns(object, &read_id())
            .await?
            .into_iter()
            .map(|item| item.column)
            .collect())
    }

    async fn describe_columns(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<DescribedColumn>> {
        let target = Target::new(self.session_id(), object)?;
        self.auxiliary(
            read.clone(),
            move |worker, op| describe(worker, op, &target, target.id(worker, op)?),
            closed,
        )?
        .await
    }

    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        self.primary_key_for_read(object, &read_id()).await
    }

    async fn primary_key_for_read(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<PrimaryKey> {
        let target = Target::new(self.session_id(), object)?;
        self.auxiliary(
            read.clone(),
            move |worker, op| primary_key(worker, op, &target, target.id(worker, op)?),
            closed,
        )?
        .await
    }

    async fn ddl(&self, object: &ObjectRef) -> Result<Ddl> {
        self.ddl_for_read(object, &read_id()).await
    }

    async fn ddl_for_read(&self, object: &ObjectRef, read: &MetadataRead) -> Result<Ddl> {
        let target = Target::new(self.session_id(), object)?;
        self.auxiliary(
            read.clone(),
            move |worker, op| {
                let id = target.id(worker, op)?;
                if target.kind == ObjectKind::Table {
                    return rebuild_table(worker, op, &target, id);
                }
                let sql = format!(
                    "SELECT definition FROM {}.sql_modules WHERE object_id = @p1",
                    target.sys()?
                );
                let rows = read_metadata(worker, op, &sql, vec![Value::Int(id)], 1)?;
                let definition = rows
                    .first()
                    .and_then(|row| row.first())
                    .ok_or_else(missing)?;
                let definition = optional_text(definition)?.ok_or_else(|| {
                    unsupported("SQL Server module definition is encrypted or unavailable")
                })?;
                Ok(Ddl::from_database(definition, "sys.sql_modules.definition"))
            },
            closed,
        )?
        .await
    }

    async fn index_details(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<IndexDetail>> {
        let target = Target::new(self.session_id(), object)?;
        self.auxiliary(
            read.clone(),
            move |worker, op| indexes(worker, op, &target, target.id(worker, op)?),
            closed,
        )?
        .await
    }

    async fn foreign_keys(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<ForeignKey>> {
        let target = Target::new(self.session_id(), object)?;
        self.auxiliary(
            read.clone(),
            move |worker, op| foreign_keys(worker, op, &target, target.id(worker, op)?),
            closed,
        )?
        .await
    }
}

fn rebuild_table(worker: &Worker<'_>, op: &Operation, target: &Target, id: i64) -> Result<Ddl> {
    let sys = target.sys()?;
    let sql = format!(
        "SELECT c.name, t.name, s.name, t.is_user_defined, c.max_length, c.precision, c.scale,
             c.is_nullable, c.collation_name, dc.definition, cc.definition,
             CAST(ic.seed_value AS nvarchar(100)), CAST(ic.increment_value AS nvarchar(100))
         FROM {sys}.columns c JOIN {sys}.types t ON t.user_type_id = c.user_type_id
         JOIN {sys}.schemas s ON s.schema_id = t.schema_id
         LEFT JOIN {sys}.default_constraints dc ON dc.object_id = c.default_object_id
         LEFT JOIN {sys}.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id
         LEFT JOIN {sys}.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id
         WHERE c.object_id = @p1 ORDER BY c.column_id"
    );
    let rows = read_metadata(worker, op, &sql, vec![Value::Int(id)], 256)?;
    if rows.is_empty() {
        return Err(missing());
    }
    let parts: Vec<_> = rows.iter().map(ddl_column).collect::<Result<_>>()?;
    let text = format!(
        "CREATE TABLE {} (\n    {}\n);",
        target.qualified_sql()?,
        parts.join(",\n    ")
    );
    Ok(Ddl::synthesized(
        text,
        "sys.columns and related catalog views. Column definitions only. Keys, indexes, storage, computed persistence and other table options are omitted.",
        env!("CARGO_PKG_VERSION"),
    ))
}

fn ddl_column(row: &Row) -> Result<String> {
    let [
        name,
        ty,
        schema,
        alias,
        length,
        precision,
        scale,
        nullable,
        collation,
        default,
        computed,
        seed,
        increment,
    ] = row.as_slice()
    else {
        return Err(unexpected());
    };
    let name = identifier(text(name)?)?;
    if let Some(expression) = optional_text(computed)? {
        return Ok(format!("{name} AS {expression}"));
    }
    let native = text(ty)?;
    let mut declaration = if flag(alias)? {
        format!("{}.{}", identifier(text(schema)?)?, identifier(native)?)
    } else {
        let length = int(&length.value)?;
        match native {
            "nvarchar" | "nchar" | "varchar" | "char" | "varbinary" | "binary" => {
                let units = if matches!(native, "nchar" | "nvarchar") {
                    length / 2
                } else {
                    length
                };
                if length == -1 {
                    format!("{native}(max)")
                } else {
                    format!("{native}({units})")
                }
            }
            "decimal" | "numeric" => format!(
                "{native}({},{})",
                int(&precision.value)?,
                int(&scale.value)?
            ),
            "datetime2" | "datetimeoffset" | "time" => format!("{native}({})", int(&scale.value)?),
            "float" => format!("float({})", int(&precision.value)?),
            _ => identifier(native)?,
        }
    };
    if let Some(collation) = optional_text(collation)? {
        declaration.push_str(" COLLATE ");
        declaration.push_str(&identifier(&collation)?);
    }
    if let (Some(seed), Some(increment)) = (optional_text(seed)?, optional_text(increment)?) {
        if seed.parse::<i128>().is_err() || increment.parse::<i128>().is_err() {
            return Err(unexpected());
        }
        write!(&mut declaration, " IDENTITY({seed},{increment})").map_err(|_| unexpected())?;
    }
    declaration.push_str(if flag(nullable)? {
        " NULL"
    } else {
        " NOT NULL"
    });
    if let Some(default) = optional_text(default)? {
        declaration.push_str(" DEFAULT ");
        declaration.push_str(&default);
    }
    Ok(format!("{name} {declaration}"))
}

fn indexes(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
    id: i64,
) -> Result<Vec<IndexDetail>> {
    let sys = target.sys()?;
    let sql = format!("SELECT i.name, i.is_unique, i.is_primary_key, i.type_desc, c.name, ic.is_descending_key, ic.key_ordinal
        FROM {sys}.indexes i JOIN {sys}.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
        LEFT JOIN {sys}.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
        WHERE i.object_id = @p1 AND i.name IS NOT NULL AND i.is_hypothetical = 0
        ORDER BY i.index_id, ic.key_ordinal, ic.index_column_id");
    let rows = read_metadata(worker, op, &sql, vec![Value::Int(id)], 512)?;
    let mut indexes: Vec<IndexDetail> = Vec::new();
    for row in &rows {
        let [name, unique, primary, kind, column, descending, order] = row.as_slice() else {
            return Err(unexpected());
        };
        let name = text(name)?;
        if indexes.last().is_none_or(|index| index.name != name) {
            indexes.push(IndexDetail {
                name: name.to_owned(),
                unique: flag(unique)?,
                primary: flag(primary)?,
                index_type: optional_text(kind)?,
                origin: None,
                parts: Vec::new(),
            });
        }
        let named = optional_text(column)?;
        let key = int(&order.value)? > 0;
        indexes
            .last_mut()
            .ok_or_else(unexpected)?
            .parts
            .push(IndexPart {
                kind: if key && named.is_some() {
                    "column"
                } else {
                    "non_key"
                },
                name: named,
                sort_order: if key {
                    Some(if flag(descending)? { "desc" } else { "asc" })
                } else {
                    None
                },
                prefix_length: None,
            });
    }
    Ok(indexes)
}

fn foreign_keys(
    worker: &Worker<'_>,
    op: &Operation,
    target: &Target,
    id: i64,
) -> Result<Vec<ForeignKey>> {
    let sys = target.sys()?;
    let sql = format!("SELECT fk.name, s.name, t.name, c.name, r.name, fk.update_referential_action_desc, fk.delete_referential_action_desc
        FROM {sys}.foreign_keys fk JOIN {sys}.foreign_key_columns fc ON fc.constraint_object_id = fk.object_id
        JOIN {sys}.tables t ON t.object_id = fc.referenced_object_id JOIN {sys}.schemas s ON s.schema_id = t.schema_id
        JOIN {sys}.columns c ON c.object_id = fc.parent_object_id AND c.column_id = fc.parent_column_id
        JOIN {sys}.columns r ON r.object_id = fc.referenced_object_id AND r.column_id = fc.referenced_column_id
        WHERE fk.parent_object_id = @p1 ORDER BY fk.object_id, fc.constraint_column_id");
    let rows: Vec<Row> = read_metadata(worker, op, &sql, vec![Value::Int(id)], 512)?;
    let catalog = match &target.catalog {
        Some(catalog) => Some(catalog.clone()),
        None => worker.context(op)?.default_catalog,
    };
    let mut keys: Vec<ForeignKey> = Vec::new();
    for row in &rows {
        let [name, schema, table, local, referenced, update, delete] = row.as_slice() else {
            return Err(unexpected());
        };
        let name = text(name)?;
        if keys.last().and_then(|key| key.name.as_deref()) != Some(name) {
            keys.push(ForeignKey {
                name: Some(name.to_owned()),
                target: QualifiedName::new(
                    catalog.clone(),
                    Some(text(schema)?.to_owned()),
                    text(table)?,
                ),
                columns: Vec::new(),
                on_update: text(update)?.replace('_', " "),
                on_delete: text(delete)?.replace('_', " "),
            });
        }
        keys.last_mut()
            .ok_or_else(unexpected)?
            .columns
            .push(ForeignKeyColumn {
                local: text(local)?.to_owned(),
                referenced: optional_text(referenced)?,
            });
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_scopes_rowcount_and_keeps_input_in_bindings() {
        let sql = "SELECT name FROM [d'b?].sys.objects WHERE name = @p1 AND object_id = @p2";
        let batch = unlimited_rows_batch(
            sql,
            &[Value::Text("kept out of SQL".into()), Value::Int(17)],
        )
        .unwrap();
        assert_eq!(
            batch,
            "EXEC sys.sp_executesql N'SET NOCOUNT ON; SET ROWCOUNT 0; SELECT name FROM [d''b?].sys.objects WHERE name = @p1 AND object_id = @p2', N'@p1 nvarchar(4000), @p2 bigint', ?, ?"
        );
    }
}
