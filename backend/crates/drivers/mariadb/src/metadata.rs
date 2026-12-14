//! MariaDB 元数据：`information_schema`（v0.2.2 起覆盖完整层级与跨库）。
//!
//! # 层级与数据来源
//!
//! | 父节点 | 子节点 | 数据来源 |
//! |---|---|---|
//! | 空（根） | 当前数据库的表 / 视图 / 序列 | `information_schema.TABLES`（当前库） |
//! | `CATALOG`（名字为空 = 目录层本身） | 本连接可见的库（database） | `information_schema.SCHEMATA` |
//! | `CATALOG`（名字为库名） | 该库的表 / 视图 / 序列 | `information_schema.TABLES` |
//! | `TABLE` | 列 / 索引 / 触发器 | `COLUMNS` / `STATISTICS` / `TRIGGERS` |
//! | `VIEW` | 列 | `COLUMNS` |
//! | `TABLE` / `VIEW` / `SEQUENCE`（`GetDdl`） | 建对象原文（`exact = true`） | `SHOW CREATE TABLE/VIEW/SEQUENCE` |
//! | 列 / 索引 / 触发器 / 序列（叶子） | 无；请求子节点报 `metadata.object_kind_unsupported` | — |
//!
//! MariaDB 的 database 映射为 catalog，**没有独立的 schema 层级**：以 `SCHEMA` 为父节点、
//! 或对象引用里带 `schema`，一律明确报 `capability.unsupported`，不伪造空 schema 层。
//!
//! # 跨库与权限
//!
//! 跨库引用必须显式给出 `catalog`（库名）；省略时用当前连接库（`DATABASE()`），
//! 但**不会**把「引用里没写库名」当成「切到别的库」。
//!
//! 存在性判定与错误分类：
//!
//! - 库在 `information_schema.SCHEMATA` 里可见 → 存在且可读，返回服务端给出的规范名；
//! - 不可见时用 `SHOW CREATE DATABASE <引用转义的库名>` 探测：`1049` → 库不存在
//!   （`metadata.object_not_found`），`1044` / `1142` → 无权限（`metadata.permission_denied`）；
//! - **已知限制**：`information_schema.SCHEMATA` 已按权限过滤，没有全局权限的账号
//!   对「不存在」与「无权限」都可能只拿到 `1044`（实测：`SHOW TABLES FROM <不存在的库>`
//!   与 `USE <不存在的库>` 都返回 1044），此时驱动按服务端的原话报
//!   `metadata.permission_denied`，不猜成「不存在」。
//!
//! # 标识符与参数
//!
//! 库名 / 表名 / 列名进 `information_schema` 查询时全部是**绑定参数**
//! （`TABLE_SCHEMA = ? AND TABLE_NAME = ?`），因此没有拼接问题；唯一需要把库名当
//! **标识符**用的地方是 `SHOW CREATE DATABASE` 探测，那里用 [`quote_identifier`]
//! 反引号引用、内部反引号成对转义（反引号、空格、中文都按字面量处理）。
//!
//! # 子节点顺序与分页
//!
//! 每一层都用 [`sqarvo_metadata::paginate_children`]：先按种类、再按限定名排序；键里带
//! 种类（列与索引可以同名）与父节点作用域。token 是不透明字符串
//! （`v1:<offset>:<指纹>`），非法 token 显式报错、绝不回退第一页。
//!
//! # 对象搜索（#84）
//!
//! `ListNodes.filter` 的名称条件与 `kinds` 都**下推进 `information_schema` 的 SQL**
//! （`TABLE_NAME LIKE CONCAT('%', ?, '%')` 等），过滤后的结果集才切页；过滤结果的 token
//! 是 `v2:<offset>:<指纹>:<过滤标签>`，换条件即 `config.invalid`。大小写与重音跟着列的
//! 排序规则（`utf8mb3_general_ci` 下 `LIKE` 折叠大小写与重音），驱动不加 `LOWER()`。

use std::fmt::Write as _;

use async_trait::async_trait;
use futures_util::StreamExt;
use mysql_async::prelude::*;
use mysql_async::{Conn, Params, Row as MyRow, Value as MyValue};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result, SessionId};
use sqarvo_driver_api::{
    ColumnDefault, ColumnMeta, ColumnType, Ddl, DriverSession, MetadataProvider, ObjectFilter,
    ObjectKind, ObjectListCapabilities, ObjectListMetadata, ObjectListPage, ObjectNode, ObjectRef,
    Page, PageRequest, PrimaryKey, PrimaryKeyColumn, QualifiedName,
};
use sqarvo_metadata::pagination::SnapshotPage;
use sqarvo_metadata::{child_key, filter_tag, mariadb_name_condition, paginate_children_filtered};

use crate::engine::Engine;
use crate::error::{NO_DATABASE, map_error, server_code};
use crate::session::MariaDbSession;

use sqarvo_driver_api::metadata::{
    Constraint, ConstraintKind, DescribedColumn, ForeignKey, ForeignKeyColumn, IndexDetail,
    IndexPart, MetadataRead, NativeTableDdl, SchemaObjectPage, TableConstraints, TableStatistics,
};

/// 元数据请求。由 [`MetadataProvider`] 构造，交给会话任务执行。
pub(crate) enum MetadataRequest {
    /// 列出子节点；`None` 表示根。`filter` 为空等价于不过滤。
    List {
        parent: Option<ObjectRef>,
        filter: ObjectFilter,
        page: PageRequest,
        include_list_metadata: bool,
    },
    /// 列出列信息。
    Columns(ObjectRef),
    /// 读取主键定义。
    PrimaryKey(ObjectRef),
    ForeignKeys(ObjectRef),
    SchemaObjects(ObjectRef, SchemaObjectPage),
    TableConstraints(ObjectRef),
    DescribeColumns(ObjectRef),
    NativeTableDdl(ObjectRef),
    TableStatistics(ObjectRef),
    IndexDetails(ObjectRef),
    /// 读取建对象原文（`SHOW CREATE ...`）。
    Ddl(ObjectRef),
}

/// 元数据回复，与 [`MetadataRequest`] 一一对应。
pub(crate) enum MetadataReply {
    Nodes(ObjectListPage),
    Columns(Vec<ColumnMeta>),
    PrimaryKey(PrimaryKey),
    ForeignKeys(Vec<ForeignKey>),
    SchemaObjects(Vec<ObjectNode>),
    TableConstraints(TableConstraints),
    DescribeColumns(Vec<DescribedColumn>),
    NativeTableDdl(NativeTableDdl),
    TableStatistics(TableStatistics),
    IndexDetails(Vec<IndexDetail>),
    Ddl(Ddl),
}

/// 在会话任务（独占连接）上执行元数据请求。
pub(crate) async fn handle(conn: &mut Conn, request: MetadataRequest) -> Result<MetadataReply> {
    match request {
        MetadataRequest::List {
            parent,
            filter,
            page,
            include_list_metadata,
        } => {
            let mut page = list_children(conn, parent.as_ref(), &filter, &page).await?;
            let capabilities = if include_list_metadata
                && wants(&filter, &ObjectKind::Table)
                && parent.as_ref().is_none_or(|parent| {
                    parent.kind == ObjectKind::Catalog
                        && (parent.qualified_name.catalog.is_some()
                            || !parent.qualified_name.name.is_empty())
                }) {
                load_list_metadata(conn, &mut page.items).await?
            } else {
                ObjectListCapabilities::default()
            };
            Ok(MetadataReply::Nodes(ObjectListPage { page, capabilities }))
        }
        MetadataRequest::Columns(object) => {
            let counts = columns(conn, &object).await?;
            Ok(MetadataReply::Columns(counts))
        }
        MetadataRequest::PrimaryKey(object) => {
            Ok(MetadataReply::PrimaryKey(primary_key(conn, &object).await?))
        }
        MetadataRequest::ForeignKeys(object) => Ok(MetadataReply::ForeignKeys(
            foreign_keys(conn, &object).await?,
        )),
        MetadataRequest::IndexDetails(object) => Ok(MetadataReply::IndexDetails(
            index_details(conn, &object).await?,
        )),
        MetadataRequest::TableStatistics(object) => Ok(MetadataReply::TableStatistics(
            table_statistics(conn, &object).await?,
        )),
        MetadataRequest::NativeTableDdl(object) => Ok(MetadataReply::NativeTableDdl(
            native_table_ddl(conn, &object).await?,
        )),
        MetadataRequest::DescribeColumns(object) => Ok(MetadataReply::DescribeColumns(
            describe_columns(conn, &object).await?,
        )),
        MetadataRequest::TableConstraints(object) => Ok(MetadataReply::TableConstraints(
            table_constraints(conn, &object).await?,
        )),
        MetadataRequest::SchemaObjects(object, page) => Ok(MetadataReply::SchemaObjects(
            schema_objects(conn, &object, &page).await?,
        )),
        MetadataRequest::Ddl(object) => Ok(MetadataReply::Ddl(ddl(conn, &object).await?)),
    }
}

impl MariaDbSession {
    async fn list_children_projected(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
        include_list_metadata: bool,
    ) -> Result<ObjectListPage> {
        if let Some(parent) = &parent {
            validate_session(self.session_id(), parent)?;
        }
        filter.validate()?;
        match self
            .metadata_call(MetadataRequest::List {
                parent,
                filter: filter.clone(),
                page: page.clone(),
                include_list_metadata,
            })
            .await?
        {
            MetadataReply::Nodes(listing) => Ok(listing),
            _ => Err(mismatched_reply()),
        }
    }
}

#[async_trait]
impl MetadataProvider for MariaDbSession {
    async fn list_children(
        &self,
        parent: Option<ObjectRef>,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_filtered(parent, &ObjectFilter::none(), page)
            .await
    }

    /// 按名称 / 种类过滤子节点（v0.2.2，#84）。
    ///
    /// 过滤在会话任务上**下推**进 `information_schema` 的 SQL
    /// （`TABLE_NAME LIKE CONCAT('%', ?, '%')` 等），不把整层读回来再筛。
    async fn list_children_filtered(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_projected(parent, filter, page, false)
            .await
            .map(|listing| listing.page)
    }

    async fn list_children_with_metadata(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<ObjectListPage> {
        self.list_children_projected(parent, filter, page, true)
            .await
    }

    async fn columns(&self, object: &ObjectRef) -> Result<Vec<ColumnMeta>> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call(MetadataRequest::Columns(object.clone()))
            .await?
        {
            MetadataReply::Columns(columns) => Ok(columns),
            _ => Err(mismatched_reply()),
        }
    }

    async fn ddl(&self, object: &ObjectRef) -> Result<Ddl> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call(MetadataRequest::Ddl(object.clone()))
            .await?
        {
            MetadataReply::Ddl(ddl) => Ok(ddl),
            _ => Err(mismatched_reply()),
        }
    }

    async fn schema_objects(
        &self,
        catalog: &ObjectRef,
        page: &SchemaObjectPage,
        read: &MetadataRead,
    ) -> Result<Vec<ObjectNode>> {
        validate_session(self.session_id(), catalog)?;
        page.validate()?;
        match self
            .metadata_call_tracked(
                MetadataRequest::SchemaObjects(catalog.clone(), page.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::SchemaObjects(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn foreign_keys(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<ForeignKey>> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::ForeignKeys(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::ForeignKeys(keys) => Ok(keys),
            _ => Err(mismatched_reply()),
        }
    }

    async fn index_details(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<IndexDetail>> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::IndexDetails(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::IndexDetails(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn table_statistics(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableStatistics> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::TableStatistics(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::TableStatistics(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn native_table_ddl(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<NativeTableDdl> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::NativeTableDdl(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::NativeTableDdl(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn describe_columns(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<DescribedColumn>> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::DescribeColumns(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::DescribeColumns(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn table_constraints(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableConstraints> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::TableConstraints(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::TableConstraints(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn primary_key_for_read(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<PrimaryKey> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call_tracked(
                MetadataRequest::PrimaryKey(object.clone()),
                Some(read.clone()),
            )
            .await?
        {
            MetadataReply::PrimaryKey(value) => Ok(value),
            _ => Err(mismatched_reply()),
        }
    }

    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        validate_session(self.session_id(), object)?;
        match self
            .metadata_call(MetadataRequest::PrimaryKey(object.clone()))
            .await?
        {
            MetadataReply::PrimaryKey(primary_key) => Ok(primary_key),
            _ => Err(mismatched_reply()),
        }
    }
}

fn mismatched_reply() -> Error {
    Error::internal("Metadata reply does not match the request")
}

pub(crate) fn validate_session(session_id: SessionId, object: &ObjectRef) -> Result<()> {
    if object.session_id != session_id {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Object Reference does not belong to the current session",
        ));
    }
    Ok(())
}

/// 该数据库没有这一层级、或本驱动不提供该层级：`capability.unsupported`。
fn unsupported_level(detail: impl Into<String>) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, detail)
}

/// 种类不适用于该操作：`metadata.object_kind_unsupported`（`INVALID_ARGUMENT`）。
fn kind_not_applicable(kind: &ObjectKind, operation: &str) -> Error {
    sqarvo_driver_api::object_kind_unsupported(kind, operation)
}

/// 对象不存在：`metadata.object_not_found`（`NOT_FOUND`）。
fn metadata_not_found(database: &str, name: &str) -> Error {
    Error::not_found(
        ErrorCode::METADATA_OBJECT_NOT_FOUND,
        format!(
            "MariaDB object {database}.{name} does not exist or is not visible to the current account in information_schema"
        ),
    )
}

/// 库不存在：`metadata.object_not_found`（`NOT_FOUND`）。
fn database_not_found(name: &str) -> Error {
    Error::not_found(
        ErrorCode::METADATA_OBJECT_NOT_FOUND,
        format!("MariaDB database {name} does not exist"),
    )
}

/// 库存在但当前账号无权读取：`metadata.permission_denied`（`PERMISSION_DENIED`）。
///
/// **不降级成「不存在」**：权限问题换授权就能解决，对象真没了只能重建。
/// 但 MariaDB 对没有全局权限的账号在两种情形下都只返回 1044，消息里如实写明这一点。
fn database_permission_denied(name: &str) -> Error {
    Error::new(
        ErrorCode::METADATA_PERMISSION_DENIED,
        sqarvo_common::ErrorCategory::PermissionDenied,
        format!(
            "The current connection cannot read metadata for database {name}. MariaDB error 1044 does not distinguish an inaccessible database from a missing one"
        ),
    )
}

/// MariaDB 标识符引用：反引号包裹，内部反引号成对转义。
///
/// 只用于**库名必须当标识符**的位置（`SHOW CREATE DATABASE` 探测）：查询
/// `information_schema` 时库名/表名都是绑定参数，不需要引用。
#[must_use]
pub(crate) fn quote_identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// 当前连接选中的数据库。未选数据库时显式失败：不能把 `NULL` 当成「没有表」。
pub(crate) async fn current_database(conn: &mut Conn) -> Result<String> {
    // 注意用 `Option<String>` 读取：`DATABASE()` 在未选库时是 NULL，
    // 直接取 `String` 会因为 NULL 转换失败而 panic（mysql_common 的 FromValue 语义）。
    let rows: Vec<MyRow> = conn
        .exec("SELECT DATABASE()", ())
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB current database"))?;
    let database = rows
        .first()
        .and_then(|row| row.get::<Option<String>, _>(0))
        .flatten();
    database
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            Error::failed_precondition(
                NO_DATABASE,
                "No default database is configured and the request did not specify one. Set a default database or select a table from a specific database in the object tree",
            )
        })
}

/// 表数据域（`BrowseTable` / 行变更 / 插入）的库归属（ADR 0024）。
///
/// - `catalog` 非空 → 用它定位，**不**与会话默认库比较（跨库浏览/写入是显式引用）；
/// - `catalog` 缺省或为空 → 回落会话当前库（旧客户端行为不变）；
/// - 会话也没有默认库 → [`current_database`] 报 `NO_DATABASE`。
///
/// 这里不执行 `USE`、不缓存「当前库」：库归属由请求携带，一个标签打开 A 库的表、
/// 另一个打开 B 库的表互不影响（ADR 0024 §2）。
pub(crate) async fn table_data_database(conn: &mut Conn, object: &ObjectRef) -> Result<String> {
    if object.qualified_name.schema.is_some() {
        return Err(unsupported_level(
            "MariaDB has no separate schema level. This object reference does not belong to the MariaDB driver",
        ));
    }
    match object.qualified_name.catalog.as_deref() {
        Some(catalog) if !catalog.is_empty() => resolve_database(conn, catalog).await,
        _ => current_database(conn).await,
    }
}

/// 校验表数据路径（`BrowseTable` / 行编辑）的对象引用，并返回对象名。
///
/// 库归属由 [`table_data_database`] 解析（ADR 0024）：`catalog` 非空就用它拼限定名，
/// 缺省才回落会话默认库。这里只校验层级与种类，**不**再断言与会话默认库一致。
pub(crate) fn object_parts(object: &ObjectRef) -> Result<&str> {
    if object.qualified_name.schema.is_some() {
        return Err(unsupported_level(
            "MariaDB has no separate schema level. This object reference does not belong to the MariaDB driver",
        ));
    }
    if !matches!(
        object.kind,
        ObjectKind::Table | ObjectKind::View | ObjectKind::Other(_)
    ) {
        return Err(kind_not_applicable(&object.kind, "Browse table data"));
    }
    let name = object.qualified_name.name.as_str();
    if name.is_empty() || name.contains('\0') {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Object name cannot be empty or contain NUL",
        ));
    }
    Ok(name)
}

/// 解析元数据请求里的对象引用：库（catalog）+ 对象名。
///
/// 省略 `catalog` 表示当前连接库；给出来就必须显式解析（跨库不隐式切换）。
async fn resolve_object(conn: &mut Conn, object: &ObjectRef) -> Result<(String, String)> {
    if object.qualified_name.schema.is_some() {
        return Err(unsupported_level(
            "MariaDB has no separate schema level. Object references cannot specify schema",
        ));
    }
    let database = match object.qualified_name.catalog.as_deref() {
        Some(catalog) if !catalog.is_empty() => resolve_database(conn, catalog).await?,
        _ => current_database(conn).await?,
    };
    let name = object.qualified_name.name.as_str();
    if name.is_empty() || name.contains('\0') {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Object name cannot be empty or contain NUL",
        ));
    }
    Ok((database, name.to_owned()))
}

/// 把请求里的库名解析成服务端规范名（`information_schema` 的排序规则大小写不敏感）。
///
/// 不可见时探测一次：`SHOW CREATE DATABASE` 是唯一能把「不存在」（1049）与
/// 「无权限」（1044/1142）分开的服务端回答——没有全局权限的账号两者都会拿到 1044。
async fn resolve_database(conn: &mut Conn, requested: &str) -> Result<String> {
    let visible: Option<String> = conn
        .exec_first(
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA
             WHERE SCHEMA_NAME = ? AND (BINARY SCHEMA_NAME = BINARY ?
                 OR @@lower_case_table_names <> 0 AND BINARY LOWER(SCHEMA_NAME) = BINARY LOWER(?))",
            (requested, requested, requested),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB database list"))?;
    if let Some(name) = visible {
        return Ok(name);
    }

    probe_database(conn, requested).await
}

/// `information_schema.SCHEMATA` 里看不到时，用 `SHOW CREATE DATABASE` 探测并分类。
async fn probe_database(conn: &mut Conn, name: &str) -> Result<String> {
    let sql = format!("SHOW CREATE DATABASE {}", quote_identifier(name));
    match conn.query_drop(sql).await {
        Ok(()) => Ok(name.to_owned()),
        Err(error) => match probe_error(server_code(&error), name) {
            Some(error) => Err(error),
            None => Err(map_error(
                error,
                "Failed to read MariaDB database information",
            )),
        },
    }
}

/// 探测到的服务端错误码 → 元数据域错误；`None` 表示不认识，由调用方按通用规则映射。
///
/// 单独拆出来是因为「1049 = 库不存在」这条分支在本测试账号下无法真实触发（没有
/// 全局权限时 MariaDB 对所有不可见库都回 1044），只能在单元测试里锁定映射。
fn probe_error(code: Option<u16>, name: &str) -> Option<Error> {
    match code {
        // ER_BAD_DB_ERROR：库确实不存在。
        Some(1049) => Some(database_not_found(name)),
        // ER_DBACCESS_DENIED_ERROR / ER_TABLEACCESS_DENIED_ERROR /
        // ER_COLUMNACCESS_DENIED_ERROR：库存在（或无法证明不存在）但不可读。
        Some(1044 | 1142 | 1143) => Some(database_permission_denied(name)),
        _ => None,
    }
}

/// 目录层本身：列出本连接可见的 database（名称条件在 SQL 里生效）。
///
/// `information_schema.SCHEMATA` 已按权限过滤：账号看不到的库不出现，这是 MariaDB 的
/// 可见性规则，不是驱动丢弃。
async fn catalog_nodes(conn: &mut Conn, filter: &ObjectFilter) -> Result<Vec<ObjectNode>> {
    if !wants(filter, &ObjectKind::Catalog) {
        return Ok(Vec::new());
    }
    let (clause, binding) = mariadb_name_condition(filter, "SCHEMA_NAME");
    let where_clause = if clause.is_empty() {
        String::new()
    } else {
        format!(" WHERE {clause}")
    };
    let sql = format!(
        "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA{where_clause} ORDER BY SCHEMA_NAME"
    );
    let params = params_of(binding);
    let rows: Vec<MyRow> = conn
        .exec(sql.as_str(), Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB database list"))?;

    let mut nodes = Vec::with_capacity(rows.len());
    for row in &rows {
        let name = required_text(row, 0, "SCHEMA_NAME")?;
        nodes.push(ObjectNode {
            // 目录节点的 `catalog` 与 `name` 都是库名：`catalog` 是它在层级里的位置，
            // `name` 让通用客户端不需要特判就能显示与回传（ADR 0019）。
            qualified_name: QualifiedName::new(Some(name.clone()), None, name.clone()),
            kind: ObjectKind::Catalog,
            display_name: name,
            // 任何库都可能有表/视图，即使现在为空。
            has_children: true,
            comment: None,
            list_metadata: None,
        });
    }
    Ok(nodes)
}

/// Catalog metadata, filtered in SQL and streamed through the snapshot paginator.
async fn list_database_objects(
    conn: &mut Conn,
    database: &str,
    filter: &ObjectFilter,
    page: &PageRequest,
) -> Result<Page<ObjectNode>> {
    let scope = format!("catalog:{database}");
    let mut pieces = Vec::new();
    let mut params = Vec::new();
    if let Some(types) = table_types(filter) {
        let quoted: Vec<String> = types.iter().map(|kind| format!("'{kind}'")).collect();
        let conditions = format!(
            "BINARY TABLE_SCHEMA = BINARY ? AND TABLE_TYPE IN ({})",
            quoted.join(",")
        );
        pieces.push(catalog_projection(
            "TABLE_NAME AS object_name, TABLE_TYPE AS object_type, TABLE_COMMENT AS object_comment,
             CASE TABLE_TYPE WHEN 'BASE TABLE' THEN 3 WHEN 'SEQUENCE' THEN 8 ELSE 4 END AS kind_order
             FROM information_schema.TABLES",
            &conditions,
            "TABLE_NAME",
            database,
            filter,
            &mut params,
        ));
    }
    if !filter.kinds.is_empty() {
        for (kind, sql_kind, order) in [
            (ObjectKind::Function, "FUNCTION", 9),
            (ObjectKind::Procedure, "PROCEDURE", 10),
        ] {
            if wants(filter, &kind) {
                pieces.push(catalog_projection(
                    &format!(
                        "ROUTINE_NAME AS object_name, ROUTINE_TYPE AS object_type,
                         ROUTINE_COMMENT AS object_comment, {order} AS kind_order
                         FROM information_schema.ROUTINES"
                    ),
                    &format!("BINARY ROUTINE_SCHEMA = BINARY ? AND ROUTINE_TYPE = '{sql_kind}'"),
                    "ROUTINE_NAME",
                    database,
                    filter,
                    &mut params,
                ));
            }
        }
        if wants(filter, &ObjectKind::Trigger) {
            pieces.push(catalog_projection(
                "TRIGGER_NAME AS object_name, 'TRIGGER' AS object_type, NULL AS object_comment,
                 11 AS kind_order FROM information_schema.TRIGGERS",
                "BINARY TRIGGER_SCHEMA = BINARY ?",
                "TRIGGER_NAME",
                database,
                filter,
                &mut params,
            ));
        }
    }
    let mut page = SnapshotPage::new(page, (!filter.is_empty()).then(|| filter_tag(filter)))?;
    if pieces.is_empty() {
        return page.finish();
    }
    let sql = format!(
        "SELECT object_name, object_type, object_comment FROM ({}) objects
         ORDER BY kind_order, BINARY object_name",
        pieces.join(" UNION ALL ")
    );
    let mut result = conn
        .exec_iter(sql, Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB object list"))?;
    let mut rows = result
        .stream::<MyRow>()
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB object list"))?
        .ok_or_else(|| Error::internal("The MariaDB catalog query returned no row stream"))?;

    let mut previous_key = None;
    while let Some(row) = rows.next().await {
        let row = row.map_err(|error| map_error(error, "Failed to read MariaDB object list"))?;
        let name = required_text(&row, 0, "object_name")?;
        let kind = match required_text(&row, 1, "object_type")?.as_str() {
            "FUNCTION" => ObjectKind::Function,
            "PROCEDURE" => ObjectKind::Procedure,
            "TRIGGER" => ObjectKind::Trigger,
            raw => table_kind(raw),
        };
        let node = ObjectNode {
            qualified_name: QualifiedName::new(Some(database.to_owned()), None, name.clone()),
            has_children: matches!(kind, ObjectKind::Table | ObjectKind::View),
            kind,
            display_name: name,
            comment: optional_text(&row, 2).filter(|text| !text.trim().is_empty()),
            list_metadata: None,
        };
        let key = child_key(&scope, &node);
        // Multi-event triggers can contribute more than one system-table row.
        if previous_key.as_ref() != Some(&key) {
            page.push(node, &key);
            previous_key = Some(key);
        }
    }

    page.finish()
}

/// Add one system-table projection with the same catalog and name-filter bindings.
fn catalog_projection(
    select: &str,
    conditions: &str,
    name_column: &str,
    database: &str,
    filter: &ObjectFilter,
    params: &mut Vec<MyValue>,
) -> String {
    let (clause, binding) = mariadb_name_condition(filter, name_column);
    params.push(MyValue::Bytes(database.as_bytes().to_vec()));
    params.extend(params_of(binding));
    if clause.is_empty() {
        format!("SELECT {select} WHERE {conditions}")
    } else {
        format!("SELECT {select} WHERE {conditions} AND {clause}")
    }
}

/// `kinds` → 可下推的 `information_schema.TABLES.TABLE_TYPE` 集合；
/// `None` 表示这一层不会有匹配。
///
/// `SYSTEM VIEW` 也归 `VIEW`（[`table_kind`] 的映射），因此过滤 `VIEW` 时两种都要取。
fn table_types(filter: &ObjectFilter) -> Option<Vec<&'static str>> {
    if filter.kinds.is_empty() {
        return Some(vec!["BASE TABLE", "VIEW", "SYSTEM VIEW", "SEQUENCE"]);
    }
    let mut types = Vec::new();
    if wants(filter, &ObjectKind::Table) {
        types.push("BASE TABLE");
    }
    if wants(filter, &ObjectKind::View) {
        types.push("VIEW");
        types.push("SYSTEM VIEW");
    }
    if wants(filter, &ObjectKind::Sequence) {
        types.push("SEQUENCE");
    }
    (!types.is_empty()).then_some(types)
}

/// 该层要不要产出这种子节点：`kinds` 为空 = 不过滤。
fn wants(filter: &ObjectFilter, kind: &ObjectKind) -> bool {
    filter.kinds.is_empty() || filter.kinds.iter().any(|candidate| candidate == kind)
}

/// 名称条件的绑定值 → 位置参数。`None` 表示没有名称条件。
fn params_of(binding: Option<String>) -> Vec<MyValue> {
    binding
        .map(|value| MyValue::Bytes(value.into_bytes()))
        .into_iter()
        .collect()
}

/// `information_schema.TABLES.TABLE_TYPE` → 种类。
///
/// MariaDB 10.3+ 的序列以 `TABLE_TYPE = 'SEQUENCE'` 出现在 `TABLES` 里（它内部是
/// 带 `SEQUENCE` 引擎的表），因此序列不需要单独的 `SHOW SEQUENCES`。
fn table_kind(raw: &str) -> ObjectKind {
    match raw {
        "BASE TABLE" => ObjectKind::Table,
        "VIEW" | "SYSTEM VIEW" => ObjectKind::View,
        "SEQUENCE" => ObjectKind::Sequence,
        other => ObjectKind::Other(other.to_owned()),
    }
}

/// 表/视图的子节点：列 + 索引（表还带触发器）。
///
/// 三种子节点各自一条查询，名称条件与 `kinds` 都下推：被 `kinds` 排除的种类连查询都
/// 不发。
async fn list_table_children(
    conn: &mut Conn,
    database: &str,
    table: &str,
    include_triggers: bool,
    filter: &ObjectFilter,
    page: &PageRequest,
) -> Result<Page<ObjectNode>> {
    let mut nodes = Vec::new();
    if wants(filter, &ObjectKind::Column) {
        for name in column_names(conn, database, table, filter).await? {
            nodes.push(child_node(database, name, ObjectKind::Column));
        }
    }
    if wants(filter, &ObjectKind::Index) {
        for name in index_names(conn, database, table, filter).await? {
            nodes.push(child_node(database, name, ObjectKind::Index));
        }
    }
    if include_triggers && wants(filter, &ObjectKind::Trigger) {
        for name in trigger_names(conn, database, table, filter).await? {
            nodes.push(child_node(database, name, ObjectKind::Trigger));
        }
    }
    paginate_children_filtered(nodes, &format!("table:{database}.{table}"), filter, page)
}

/// 表/视图里的列名（按列序号，名称条件在 SQL 里）。
async fn column_names(
    conn: &mut Conn,
    database: &str,
    table: &str,
    filter: &ObjectFilter,
) -> Result<Vec<String>> {
    let (clause, binding) = mariadb_name_condition(filter, "COLUMN_NAME");
    let extra = if clause.is_empty() {
        String::new()
    } else {
        format!(" AND {clause}")
    };
    let sql = format!(
        "SELECT COLUMN_NAME FROM information_schema.COLUMNS \
         WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?{extra} ORDER BY ORDINAL_POSITION"
    );
    let mut params = vec![
        MyValue::Bytes(database.as_bytes().to_vec()),
        MyValue::Bytes(table.as_bytes().to_vec()),
    ];
    params.extend(params_of(binding));
    let rows: Vec<MyRow> = conn
        .exec(sql.as_str(), Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB column names"))?;
    rows.iter()
        .map(|row| required_text(row, 0, "COLUMN_NAME"))
        .collect()
}

/// 表上的索引（`STATISTICS` 每个索引列一行，按索引名去重）。
///
/// 主键索引的名字是 `PRIMARY`；`information_schema` 只展示当前账号可见的索引。
async fn index_names(
    conn: &mut Conn,
    database: &str,
    table: &str,
    filter: &ObjectFilter,
) -> Result<Vec<String>> {
    let (clause, binding) = mariadb_name_condition(filter, "INDEX_NAME");
    let extra = if clause.is_empty() {
        String::new()
    } else {
        format!(" AND {clause}")
    };
    let sql = format!(
        "SELECT INDEX_NAME FROM information_schema.STATISTICS \
         WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?{extra} \
         GROUP BY INDEX_NAME, BINARY INDEX_NAME ORDER BY INDEX_NAME, BINARY INDEX_NAME"
    );
    let mut params = vec![
        MyValue::Bytes(database.as_bytes().to_vec()),
        MyValue::Bytes(table.as_bytes().to_vec()),
    ];
    params.extend(params_of(binding));
    let rows: Vec<MyRow> = conn
        .exec(sql.as_str(), Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB index list"))?;
    rows.iter()
        .map(|row| required_text(row, 0, "INDEX_NAME"))
        .collect()
}

/// 表上的触发器。
///
/// 没有 `TRIGGER` 权限的账号在 `information_schema.TRIGGERS` 里看不到行（这是
/// MariaDB 的可见性规则），因此这里可能比真实触发器少——它不会报错，也不会伪造。
async fn trigger_names(
    conn: &mut Conn,
    database: &str,
    table: &str,
    filter: &ObjectFilter,
) -> Result<Vec<String>> {
    let (clause, binding) = mariadb_name_condition(filter, "TRIGGER_NAME");
    let extra = if clause.is_empty() {
        String::new()
    } else {
        format!(" AND {clause}")
    };
    let sql = format!(
        "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS \
         WHERE BINARY TRIGGER_SCHEMA = BINARY ? AND BINARY EVENT_OBJECT_TABLE = BINARY ?{extra} ORDER BY TRIGGER_NAME"
    );
    let mut params = vec![
        MyValue::Bytes(database.as_bytes().to_vec()),
        MyValue::Bytes(table.as_bytes().to_vec()),
    ];
    params.extend(params_of(binding));
    let rows: Vec<MyRow> = conn
        .exec(sql.as_str(), Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB trigger list"))?;
    rows.iter()
        .map(|row| required_text(row, 0, "TRIGGER_NAME"))
        .collect()
}

fn child_node(database: &str, name: String, kind: ObjectKind) -> ObjectNode {
    ObjectNode {
        // 子节点的 catalog 填满：前端把它原样回传给 `GetColumns` / `GetPrimaryKey`。
        qualified_name: QualifiedName::new(Some(database.to_owned()), None, name.clone()),
        kind,
        display_name: name,
        // 列/索引/触发器都是叶子。
        has_children: false,
        // `comment` 是数据库里的注释原文；列/索引这一层没有可展示的注释。
        comment: None,
        list_metadata: None,
    }
}

/// 列出子节点。父节点为空 = 根 = 当前连接库的表 / 视图 / 序列（v0.2.1 行为不变）。
async fn list_children(
    conn: &mut Conn,
    parent: Option<&ObjectRef>,
    filter: &ObjectFilter,
    page: &PageRequest,
) -> Result<Page<ObjectNode>> {
    let Some(parent) = parent else {
        let database = current_database(conn).await?;
        return list_database_objects(conn, &database, filter, page).await;
    };

    match &parent.kind {
        ObjectKind::Catalog => {
            if parent.qualified_name.schema.is_some() {
                return Err(unsupported_level(
                    "MariaDB has no separate schema level. Catalog references cannot specify schema",
                ));
            }
            let Some(requested) = catalog_target(parent)? else {
                return paginate_children_filtered(
                    catalog_nodes(conn, filter).await?,
                    "catalog-layer",
                    filter,
                    page,
                );
            };
            let database = resolve_database(conn, &requested).await?;
            list_database_objects(conn, &database, filter, page).await
        }
        ObjectKind::Table | ObjectKind::View => {
            let (database, name) = resolve_object(conn, parent).await?;
            let Some(found) = find_table_entry(conn, &database, &name).await? else {
                return Err(metadata_not_found(&database, &name));
            };
            let expected = if parent.kind == ObjectKind::Table {
                ObjectKind::Table
            } else {
                ObjectKind::View
            };
            if found.kind != expected {
                return Err(kind_not_applicable(
                    &parent.kind,
                    &format!(
                        "Expand child nodes ({database}.{} is {})",
                        found.name,
                        found.kind.as_str()
                    ),
                ));
            }
            list_table_children(
                conn,
                &database,
                &found.name,
                matches!(expected, ObjectKind::Table),
                filter,
                page,
            )
            .await
        }
        ObjectKind::Schema => Err(unsupported_level(
            "MariaDB exposes databases as catalogs and has no separate schema level",
        )),
        ObjectKind::MaterializedView | ObjectKind::Type => Err(unsupported_level(format!(
            "The MariaDB driver does not support listing {} objects at this level",
            parent.kind.as_str()
        ))),
        ObjectKind::Column
        | ObjectKind::Index
        | ObjectKind::Function
        | ObjectKind::Procedure
        | ObjectKind::Trigger
        | ObjectKind::Sequence
        | ObjectKind::Other(_) => Err(kind_not_applicable(&parent.kind, "Expand child nodes")),
    }
}

/// 解析目录层请求里的库名：`None` 表示「目录层本身」，要列出全部 database。
///
/// 目录节点的 `catalog` 与 `name` 都可能是库名（见 [`catalog_nodes`]），两者都给且
/// 不一致说明请求自相矛盾，按 `config.invalid` 拒绝，而不是猜一个。
fn catalog_target(parent: &ObjectRef) -> Result<Option<String>> {
    let from_catalog = parent.qualified_name.catalog.as_deref();
    let from_name = parent.qualified_name.name.as_str();
    match (from_catalog, from_name) {
        (None, "") => Ok(None),
        (Some(catalog), "") => Ok(Some(catalog.to_owned())),
        (None, name) => Ok(Some(name.to_owned())),
        (Some(catalog), name) if catalog.eq_ignore_ascii_case(name) => Ok(Some(catalog.to_owned())),
        (Some(catalog), name) => Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            format!("Inconsistent catalog reference: catalog={catalog}, name={name}"),
        )),
    }
}

pub(crate) async fn columns(conn: &mut Conn, object: &ObjectRef) -> Result<Vec<ColumnMeta>> {
    check_column_kind(&object.kind)?;
    let (database, name) = resolve_object(conn, object).await?;
    let Some(table) = find_table_entry(conn, &database, &name).await? else {
        return Err(metadata_not_found(&database, &name));
    };
    if table.kind == ObjectKind::Sequence {
        // 引用里写的是 Table、实际是序列：种类用错了，不是「不存在」。
        return Err(kind_not_applicable(
            &object.kind,
            &format!(
                "Read column information ({database}.{} is a sequence)",
                table.name
            ),
        ));
    }

    let rows: Vec<MyRow> = conn
        .exec(
            "SELECT COLUMN_NAME, ORDINAL_POSITION, COLUMN_TYPE, DATA_TYPE, IS_NULLABLE, \
                    CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, \
                    COLUMN_DEFAULT, CHARACTER_SET_NAME, COLLATION_NAME, EXTRA, HEX(COLUMN_DEFAULT) \
             FROM information_schema.COLUMNS \
             WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ? \
             ORDER BY ORDINAL_POSITION",
            (database.clone(), table.name.clone()),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB column information"))?;

    let engine = Engine::on(conn);
    let no_backslash_escapes = conn.last_ok_packet().is_some_and(|response| {
        response
            .status_flags()
            .contains(mysql_async::consts::StatusFlags::SERVER_STATUS_NO_BACKSLASH_ESCAPES)
    });
    let mut columns = Vec::with_capacity(rows.len());
    for row in &rows {
        let column_name = required_text(row, 0, "COLUMN_NAME")?;
        let ordinal = required_u64(row, 1, "ORDINAL_POSITION")?;
        let original_type = required_text(row, 2, "COLUMN_TYPE")?;
        let data_type = required_text(row, 3, "DATA_TYPE")?;
        let nullable = required_text(row, 4, "IS_NULLABLE")?.eq_ignore_ascii_case("YES");
        let length = optional_u64(row, 5);
        let precision = optional_u64(row, 6);
        let scale = optional_i64(row, 7);
        let raw_default = if engine == Engine::MySql
            && matches!(data_type.as_str(), "binary" | "varbinary")
            && !optional_text(row, 11).is_some_and(|extra| extra.contains("DEFAULT_GENERATED"))
        {
            optional_text(row, 12)
        } else {
            optional_text(row, 8)
        };
        let default_value = if engine == Engine::MySql {
            mysql_default(
                raw_default,
                &data_type,
                optional_text(row, 11).as_deref().unwrap_or_default(),
                nullable,
                no_backslash_escapes,
            )
        } else {
            column_default(raw_default.as_deref())
        };

        columns.push(ColumnMeta {
            name: column_name,
            // `ORDINAL_POSITION` 从 1 开始，SPI 的 ordinal 与结果集一致按 0 开始。
            ordinal: u32::try_from(ordinal.saturating_sub(1)).unwrap_or(u32::MAX),
            column_type: if engine == Engine::MySql && data_type == "bit" {
                ColumnType::Binary {
                    length: precision.and_then(|bits| u32::try_from(bits.div_ceil(8)).ok()),
                }
            } else {
                map_column_type(&data_type, &original_type, length, precision, scale)
            },
            nullable,
            original_type_name: Some(original_type),
            default_value,
            // `information_schema` 只对字符型列给出这两个值；数值/二进制列为 NULL，
            // 这里保持 `None`（不适用），不填 `binary` 之类的推测值。
            character_set: optional_text(row, 9).filter(|text| !text.trim().is_empty()),
            collation: optional_text(row, 10).filter(|text| !text.trim().is_empty()),
        });
    }

    if columns.is_empty() {
        // 已确认表存在却读不到列：通常是权限过滤（information_schema 只展示可见对象）。
        return Err(metadata_not_found(&database, &name));
    }
    Ok(columns)
}

/// `GetColumns` / `GetPrimaryKey` 只对表与视图成立；其余种类显式分类。
fn check_column_kind(kind: &ObjectKind) -> Result<()> {
    match kind {
        ObjectKind::Table | ObjectKind::View | ObjectKind::Other(_) => Ok(()),
        // 序列是叶子，没有列；把「种类用错了」和「这一层不存在」分开报。
        ObjectKind::Sequence => Err(kind_not_applicable(kind, "Read column information")),
        ObjectKind::Schema => Err(unsupported_level("MariaDB has no separate schema level")),
        other => Err(kind_not_applicable(other, "Read column information")),
    }
}

async fn schema_objects(
    conn: &mut Conn,
    catalog: &ObjectRef,
    page: &SchemaObjectPage,
) -> Result<Vec<ObjectNode>> {
    if catalog.qualified_name.schema.is_some() {
        return Err(unsupported_level(
            "MariaDB does not have a separate schema level",
        ));
    }
    let database = catalog_target(catalog)?.ok_or_else(|| {
        Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Schema pagination requires a database",
        )
    })?;
    let database = resolve_database(conn, &database).await?;
    let mut sql = String::from(
        "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VIEW')
           AND BINARY TABLE_NAME > BINARY ?",
    );
    let mut params = vec![
        MyValue::Bytes(database.as_bytes().to_vec()),
        MyValue::Bytes(database.as_bytes().to_vec()),
        MyValue::Bytes(page.after.clone().unwrap_or_default().into_bytes()),
    ];
    if !page.tables.is_empty() {
        let placeholders = vec!["BINARY ?"; page.tables.len()].join(", ");
        let _ = write!(sql, " AND BINARY TABLE_NAME IN ({placeholders})");
        params.extend(
            page.tables
                .iter()
                .map(|name| MyValue::Bytes(name.as_bytes().to_vec())),
        );
    }
    sql.push_str(" ORDER BY BINARY TABLE_NAME LIMIT ?");
    params.push(MyValue::UInt(u64::from(page.limit)));
    let rows: Vec<MyRow> = conn
        .exec(sql, Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB schema page"))?;
    rows.iter()
        .map(|row| {
            let name = required_text(row, 0, "TABLE_NAME")?;
            Ok(ObjectNode {
                qualified_name: QualifiedName::new(Some(database.clone()), None, name.clone()),
                kind: table_kind(&required_text(row, 1, "TABLE_TYPE")?),
                display_name: name,
                has_children: true,
                comment: None,
                list_metadata: None,
            })
        })
        .collect()
}

async fn schema_target(conn: &mut Conn, object: &ObjectRef) -> Result<(String, FoundTable)> {
    check_column_kind(&object.kind)?;
    let (database, name) = resolve_object(conn, object).await?;
    let Some(table) = find_table_entry(conn, &database, &name).await? else {
        return Err(metadata_not_found(&database, &name));
    };
    if !matches!(table.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(kind_not_applicable(&table.kind, "Read Table Structure"));
    }
    Ok((database, table))
}

async fn index_details(conn: &mut Conn, object: &ObjectRef) -> Result<Vec<IndexDetail>> {
    let (database, table) = schema_target(conn, object).await?;
    let expression = if Engine::on(conn) == Engine::MySql && conn.server_version() >= (8, 0, 13) {
        "EXPRESSION"
    } else {
        "NULL"
    };
    let rows: Vec<MyRow> = conn
        .exec(
            format!("SELECT INDEX_NAME, NON_UNIQUE, INDEX_TYPE, COLUMN_NAME, COLLATION, SUB_PART, {expression}
         FROM information_schema.STATISTICS
         WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
         ORDER BY BINARY INDEX_NAME, SEQ_IN_INDEX LIMIT 1001"),
            (database, table.name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB Index Details"))?;
    if rows.len() > 1000 {
        return Err(schema_limit());
    }
    let mut indexes: Vec<IndexDetail> = Vec::new();
    for row in &rows {
        let name = required_text(row, 0, "INDEX_NAME")?;
        if indexes.last().is_none_or(|index| index.name != name) {
            indexes.push(IndexDetail {
                primary: name == "PRIMARY",
                name,
                unique: required_u64(row, 1, "NON_UNIQUE")? == 0,
                index_type: optional_text(row, 2),
                origin: None,
                parts: Vec::new(),
            });
        }
        if let Some(index) = indexes.last_mut() {
            let (kind, name) = match (optional_text(row, 3), optional_text(row, 6)) {
                (Some(name), _) => ("column", Some(name)),
                (None, Some(expression)) => ("expression", Some(expression)),
                (None, None) => ("unknown", None),
            };
            index.parts.push(IndexPart {
                kind,
                name,
                sort_order: match optional_text(row, 4).as_deref() {
                    Some("A") => Some("asc"),
                    Some("D") => Some("desc"),
                    _ => None,
                },
                prefix_length: optional_u64(row, 5),
            });
        }
    }
    Ok(indexes)
}

fn schema_limit() -> Error {
    Error::new(
        ErrorCode::MCP_RESULT_TOO_LARGE,
        ErrorCategory::ResourceExhausted,
        "MariaDB metadata exceeds the per-request limit",
    )
}

async fn describe_columns(conn: &mut Conn, object: &ObjectRef) -> Result<Vec<DescribedColumn>> {
    let (database, table) = schema_target(conn, object).await?;
    let generated = Engine::on(conn).generated();
    let rows: Vec<MyRow> = conn
        .exec(
            format!(
                "SELECT COLUMN_NAME, EXTRA, COLUMN_COMMENT, {generated}, GENERATION_EXPRESSION
         FROM information_schema.COLUMNS
         WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
         ORDER BY ORDINAL_POSITION LIMIT 1001"
            ),
            (&database, &table.name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB column properties"))?;
    if rows.len() > 1000 {
        return Err(schema_limit());
    }
    let mut attributes = std::collections::HashMap::with_capacity(rows.len());
    for row in &rows {
        let name = required_text(row, 0, "COLUMN_NAME")?;
        let identity = optional_text(row, 1)
            .is_some_and(|extra| {
                extra
                    .split_ascii_whitespace()
                    .any(|flag| flag.eq_ignore_ascii_case("auto_increment"))
            })
            .then_some("auto_increment");
        let comment = optional_text(row, 2).filter(|comment| !comment.is_empty());
        let generated = match optional_text(row, 3).as_deref() {
            Some("ALWAYS") => Some(true),
            Some("NEVER") => Some(false),
            _ => None,
        };
        let generation_expression = optional_text(row, 4).filter(|value| !value.is_empty());
        attributes.insert(name, (identity, comment, generated, generation_expression));
    }
    let resolved = ObjectRef {
        session_id: object.session_id,
        qualified_name: QualifiedName::new(Some(database), None, table.name),
        kind: table.kind,
    };
    columns(conn, &resolved)
        .await?
        .into_iter()
        .map(|column| {
            let Some((identity, comment, generated, generation_expression)) =
                attributes.remove(&column.name)
            else {
                return Err(Error::internal(
                    "The MariaDB column catalog changed during the read",
                ));
            };
            Ok(DescribedColumn {
                column,
                identity,
                comment,
                generated,
                generation_expression,
            })
        })
        .collect()
}

async fn table_constraints(conn: &mut Conn, object: &ObjectRef) -> Result<TableConstraints> {
    let (database, table) = schema_target(conn, object).await?;
    let rows: Vec<MyRow> = conn
        .exec(
            "SELECT c.CONSTRAINT_NAME, c.CONSTRAINT_TYPE, k.COLUMN_NAME
         FROM information_schema.TABLE_CONSTRAINTS AS c
         LEFT JOIN information_schema.KEY_COLUMN_USAGE AS k
           ON BINARY k.TABLE_SCHEMA = BINARY c.TABLE_SCHEMA
          AND BINARY k.TABLE_NAME = BINARY c.TABLE_NAME
          AND BINARY k.CONSTRAINT_NAME = BINARY c.CONSTRAINT_NAME
          AND c.CONSTRAINT_TYPE IN ('PRIMARY KEY', 'UNIQUE')
         WHERE BINARY c.TABLE_SCHEMA = BINARY ? AND BINARY c.TABLE_NAME = BINARY ?
           AND c.CONSTRAINT_TYPE <> 'FOREIGN KEY'
         ORDER BY BINARY c.CONSTRAINT_TYPE, BINARY c.CONSTRAINT_NAME, k.ORDINAL_POSITION
         LIMIT 1001",
            (&database, &table.name),
        )
        .await
        .map_err(|error| map_error(error, "Reading MariaDB constraints failed"))?;
    if rows.len() > 1000 {
        return Err(schema_limit());
    }
    let mut constraints: Vec<Constraint> = Vec::new();
    for row in &rows {
        let name = required_text(row, 0, "CONSTRAINT_NAME")?;
        let kind = match required_text(row, 1, "CONSTRAINT_TYPE")?.as_str() {
            "PRIMARY KEY" => ConstraintKind::PrimaryKey,
            "UNIQUE" => ConstraintKind::Unique,
            "CHECK" => ConstraintKind::Check,
            name => ConstraintKind::Other(name.to_owned()),
        };
        if constraints.last().is_none_or(|constraint| {
            constraint.name.as_deref() != Some(&name) || constraint.kind != kind
        }) {
            constraints.push(Constraint {
                name: Some(name),
                kind,
                columns: None,
                check_expression: None,
            });
        }
        if let Some(column) = optional_text(row, 2)
            && let Some(constraint) = constraints.last_mut()
        {
            constraint.columns.get_or_insert_with(Vec::new).push(column);
        }
    }
    let mut warnings = Vec::new();
    if constraints
        .iter()
        .any(|constraint| constraint.kind == ConstraintKind::Check)
    {
        fill_check_expressions(
            conn,
            &database,
            &table.name,
            &mut constraints,
            &mut warnings,
        )
        .await?;
    }
    Ok(TableConstraints {
        constraints,
        foreign_keys: foreign_keys(conn, object).await?,
        warnings,
    })
}

async fn fill_check_expressions(
    conn: &mut Conn,
    database: &str,
    table: &str,
    constraints: &mut [Constraint],
    warnings: &mut Vec<&'static str>,
) -> Result<()> {
    let engine = Engine::on(conn);
    let sql = match engine {
        Engine::MariaDb => {
            "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS
            WHERE BINARY CONSTRAINT_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ? LIMIT 1001"
        }
        Engine::MySql => {
            "SELECT c.CONSTRAINT_NAME, c.CHECK_CLAUSE
            FROM information_schema.CHECK_CONSTRAINTS AS c
            JOIN information_schema.TABLE_CONSTRAINTS AS t
              ON BINARY c.CONSTRAINT_SCHEMA = BINARY t.CONSTRAINT_SCHEMA
             AND BINARY c.CONSTRAINT_NAME = BINARY t.CONSTRAINT_NAME
             AND t.CONSTRAINT_TYPE = 'CHECK'
            WHERE BINARY t.TABLE_SCHEMA = BINARY ? AND BINARY t.TABLE_NAME = BINARY ? LIMIT 1001"
        }
    };
    let result: std::result::Result<Vec<MyRow>, _> = conn.exec(sql, (database, table)).await;
    match result {
        Ok(rows) if rows.len() <= 1000 => {
            for row in &rows {
                let name = required_text(row, 0, "CONSTRAINT_NAME")?;
                if let Some(check) = constraints.iter_mut().find(|check| {
                    check.kind == ConstraintKind::Check && check.name.as_deref() == Some(&name)
                }) {
                    check.check_expression = optional_text(row, 1);
                }
            }
        }
        Ok(_) => return Err(schema_limit()),
        Err(error) if matches!(server_code(&error), Some(1054 | 1109 | 1146)) => {}
        Err(error) => return Err(map_error(error, "Failed to read MariaDB CHECK expression")),
    }
    if constraints
        .iter()
        .any(|check| check.kind == ConstraintKind::Check && check.check_expression.is_none())
    {
        warnings.push(match engine {
            Engine::MariaDb => "mariadb_check_expression_unavailable",
            Engine::MySql => "mysql_check_expression_unavailable",
        });
    }
    Ok(())
}

async fn native_table_ddl(conn: &mut Conn, object: &ObjectRef) -> Result<NativeTableDdl> {
    let (database, table) = schema_target(conn, object).await?;
    let kind = if table.kind == ObjectKind::View {
        "view"
    } else {
        "table"
    };
    let mode: Option<String> = conn
        .query_first("SELECT @@SESSION.sql_mode")
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB SQL mode"))?;
    let engine = Engine::on(conn);
    let complete = mode.as_deref().is_some_and(native_definition_complete)
        && native_columns_visible(conn).await?;
    let ddl = show_create(
        conn,
        if kind == "view" { "VIEW" } else { "TABLE" },
        &database,
        &table.name,
    )
    .await?;
    if ddl.text.len() > sqarvo_driver_api::metadata::NATIVE_TABLE_DDL_LIMIT as usize {
        return Ok(NativeTableDdl {
            kind,
            dialect: engine.id(),
            ddl: None,
            complete: false,
        });
    }
    if kind == "table" && !is_local_table_definition(&ddl.text) {
        return Err(unsupported_level(
            "The native definition uses connection options or does not confirm a local storage engine",
        ));
    }
    Ok(NativeTableDdl {
        kind,
        dialect: engine.id(),
        ddl: Some(ddl),
        complete,
    })
}

/// MySQL can hide generated invisible keys from both SHOW CREATE and the catalog.
pub(crate) async fn native_columns_visible(conn: &mut Conn) -> Result<bool> {
    if Engine::on(conn) == Engine::MariaDb || conn.server_version() < (8, 0, 30) {
        return Ok(true);
    }
    conn.query_first("SELECT @@SESSION.show_gipk_in_create_table_and_information_schema")
        .await
        .map(|visible| visible == Some(true))
        .map_err(|error| map_error(error, "Could not verify MySQL invisible key visibility"))
}

pub(crate) fn native_definition_complete(mode: &str) -> bool {
    !mode.split(',').any(|flag| {
        matches!(
            flag,
            "NO_TABLE_OPTIONS"
                | "NO_FIELD_OPTIONS"
                | "NO_KEY_OPTIONS"
                | "ANSI"
                | "DB2"
                | "POSTGRESQL"
                | "MSSQL"
                | "MAXDB"
                | "ORACLE"
        )
    })
}

/// Verify the actual SHOW CREATE response. Checking TABLES.ENGINE first would
/// allow concurrent DDL to replace the table between the check and the read.
pub(crate) fn is_local_table_definition(sql: &str) -> bool {
    use sqlparser::dialect::MySqlDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};
    let Ok(tokens) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return false;
    };
    let mut tokens = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)));
    let mut depth = 0usize;
    let mut definition_closed = false;
    let mut local = false;
    while let Some(token) = tokens.next() {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                definition_closed |= depth == 0;
            }
            Token::Word(word) if definition_closed && depth == 0 && word.quote_style.is_none() => {
                if word.value.eq_ignore_ascii_case("CONNECTION") {
                    return false;
                }
                if word.value.eq_ignore_ascii_case("ENGINE") {
                    if tokens.next() != Some(&Token::Eq) {
                        return false;
                    }
                    let Some(Token::Word(engine)) = tokens.next() else {
                        return false;
                    };
                    local = ["InnoDB", "Aria", "MyISAM", "MEMORY"]
                        .iter()
                        .any(|allowed| engine.value.eq_ignore_ascii_case(allowed));
                    if !local {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    local
}

/// Load properties only for base tables in the already selected page. Database
/// collation applies to the identity listing, but the join back to rows is exact.
async fn load_list_metadata(
    conn: &mut Conn,
    nodes: &mut [ObjectNode],
) -> Result<ObjectListCapabilities> {
    let capabilities = ObjectListCapabilities {
        table_properties: true,
        table_statistics: metadata_statistics_safe(conn).await?,
    };
    let mut tables: Vec<_> = nodes
        .iter_mut()
        .filter(|node| node.kind == ObjectKind::Table)
        .collect();
    let Some(database) = tables
        .first()
        .and_then(|node| node.qualified_name.catalog.as_deref())
    else {
        return Ok(capabilities);
    };
    let statistics_columns = if capabilities.table_statistics {
        "TABLE_ROWS, DATA_LENGTH, INDEX_LENGTH, ENGINE"
    } else {
        "NULL, NULL, NULL, NULL"
    };
    let placeholders = vec!["?"; tables.len()].join(", ");
    let sql = format!(
        "SELECT TABLE_NAME, CAST(CREATE_TIME AS CHAR), CAST(UPDATE_TIME AS CHAR), TABLE_COMMENT,
                {statistics_columns}
         FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'
           AND BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME IN ({placeholders})"
    );
    let mut params = vec![MyValue::Bytes(database.as_bytes().to_vec()); 2];
    params.extend(
        tables
            .iter()
            .map(|node| MyValue::Bytes(node.qualified_name.name.as_bytes().to_vec())),
    );
    let rows: Vec<MyRow> = conn
        .exec(sql, Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB object list properties"))?;
    let mut properties = std::collections::HashMap::with_capacity(rows.len());
    for row in &rows {
        let name = required_text(row, 0, "TABLE_NAME")?;
        let row_count = optional_u64(row, 4);
        let size_bytes = optional_u64(row, 5)
            .zip(optional_u64(row, 6))
            .and_then(|(data, index)| data.checked_add(index));
        properties.insert(
            name,
            ObjectListMetadata {
                row_count,
                row_count_exact: row_count.is_some()
                    && optional_text(row, 7).is_some_and(|engine| engine == "MyISAM"),
                size_bytes,
                created_at: optional_text(row, 1),
                modified_at: optional_text(row, 2),
                comment: optional_text(row, 3),
            },
        );
    }
    for node in &mut tables {
        node.list_metadata = properties.remove(&node.qualified_name.name);
    }
    Ok(capabilities)
}

async fn metadata_statistics_safe(conn: &mut Conn) -> Result<bool> {
    let refresh: Option<u64> = conn
        .query_first("SELECT @@GLOBAL.innodb_stats_on_metadata")
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB metadata statistics settings"))?;
    Ok(refresh == Some(0))
}

async fn table_statistics(conn: &mut Conn, object: &ObjectRef) -> Result<TableStatistics> {
    if !metadata_statistics_safe(conn).await? {
        return Err(unsupported_level(
            "The MariaDB configuration may update statistics when reading metadata",
        ));
    }
    let (database, table) = schema_target(conn, object).await?;
    let row: Option<MyRow> = conn
        .exec_first(
            "SELECT TABLE_ROWS, DATA_LENGTH, INDEX_LENGTH, ENGINE FROM information_schema.TABLES
         WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?",
            (&database, &table.name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB table statistics"))?;
    let row = row.ok_or_else(|| metadata_not_found(&database, &table.name))?;
    Ok(TableStatistics {
        row_count: optional_u64(&row, 0),
        row_count_exact: optional_text(&row, 3).is_some_and(|engine| engine == "MyISAM"),
        data_bytes: optional_u64(&row, 1),
        index_bytes: optional_u64(&row, 2),
        source: "information_schema.TABLES",
    })
}

async fn foreign_keys(conn: &mut Conn, object: &ObjectRef) -> Result<Vec<ForeignKey>> {
    check_column_kind(&object.kind)?;
    let (database, name) = resolve_object(conn, object).await?;
    let Some(table) = find_table_entry(conn, &database, &name).await? else {
        return Err(metadata_not_found(&database, &name));
    };
    let rows: Vec<MyRow> = conn
        .exec(
            "SELECT k.CONSTRAINT_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME,
                    k.COLUMN_NAME, k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE
             FROM information_schema.KEY_COLUMN_USAGE k
             JOIN information_schema.REFERENTIAL_CONSTRAINTS r
               ON BINARY r.CONSTRAINT_SCHEMA = BINARY k.CONSTRAINT_SCHEMA
              AND BINARY r.TABLE_NAME = BINARY k.TABLE_NAME
              AND BINARY r.CONSTRAINT_NAME = BINARY k.CONSTRAINT_NAME
             WHERE BINARY k.TABLE_SCHEMA = BINARY ? AND BINARY k.TABLE_NAME = BINARY ?
               AND k.REFERENCED_TABLE_NAME IS NOT NULL
             ORDER BY BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION LIMIT 1001",
            (database, table.name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB foreign keys"))?;
    if rows.len() > 1000 {
        return Err(Error::new(
            ErrorCode::MCP_RESULT_TOO_LARGE,
            ErrorCategory::ResourceExhausted,
            "The number of extra-key columns exceeds the metadata reading limit",
        ));
    }
    let mut keys: Vec<ForeignKey> = Vec::new();
    for row in &rows {
        let name = required_text(row, 0, "CONSTRAINT_NAME")?;
        if keys.last().and_then(|key| key.name.as_deref()) != Some(name.as_str()) {
            keys.push(ForeignKey {
                name: Some(name),
                target: QualifiedName::new(
                    Some(required_text(row, 1, "REFERENCED_TABLE_SCHEMA")?),
                    None,
                    required_text(row, 2, "REFERENCED_TABLE_NAME")?,
                ),
                columns: Vec::new(),
                on_update: required_text(row, 5, "UPDATE_RULE")?,
                on_delete: required_text(row, 6, "DELETE_RULE")?,
            });
        }
        if let Some(key) = keys.last_mut() {
            key.columns.push(ForeignKeyColumn {
                local: required_text(row, 3, "COLUMN_NAME")?,
                referenced: Some(required_text(row, 4, "REFERENCED_COLUMN_NAME")?),
            });
        }
    }
    Ok(keys)
}

pub(crate) async fn primary_key(conn: &mut Conn, object: &ObjectRef) -> Result<PrimaryKey> {
    check_column_kind(&object.kind)?;
    let (database, name) = resolve_object(conn, object).await?;
    let Some(table) = find_table_entry(conn, &database, &name).await? else {
        return Err(metadata_not_found(&database, &name));
    };

    let rows: Vec<MyRow> = conn
        .exec(
            "SELECT COLUMN_NAME, ORDINAL_POSITION FROM information_schema.KEY_COLUMN_USAGE \
             WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ? AND CONSTRAINT_NAME = 'PRIMARY' \
             ORDER BY ORDINAL_POSITION",
            (database, table.name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB primary key"))?;

    let mut columns = Vec::with_capacity(rows.len());
    for row in &rows {
        let column_name = required_text(row, 0, "COLUMN_NAME")?;
        let position = required_u64(row, 1, "ORDINAL_POSITION")?;
        columns.push(PrimaryKeyColumn {
            name: column_name,
            position: u32::try_from(position).unwrap_or(u32::MAX),
        });
    }
    Ok(PrimaryKey::new(columns))
}

/// 读取建对象原文：MariaDB 的 `SHOW CREATE TABLE` / `SHOW CREATE VIEW` /
/// `SHOW CREATE SEQUENCE` 返回服务端自己保存的语句，因此这条路径**永远是原文**
/// （`exact = true`、`source = Database`）。
///
/// # 列的选择
///
/// `SHOW CREATE TABLE` 返回 2 列（`Table`、`Create Table`），而 `SHOW CREATE VIEW`
/// 返回 4 列（`View`、`Create View`、`character_set_client`、`collation_connection`）。
/// 因此**不能按下标取「最后一列」**：两种语句的 DDL 都在第 2 列（下标 1）。取到后
/// 再校验它以 `CREATE ` 开头且包含对应的关键字（`TABLE` / `VIEW` / `SEQUENCE`）——
/// 列一旦错位（版本差异、驱动把字符集列当 DDL）就报内部错误，不把半截文本当 DDL。
///
/// # 不支持的种类
///
/// - `INDEX`：MariaDB 不为索引保存独立 DDL（索引定义在所属表的 `CREATE TABLE` 里），
///   而 `ObjectRef` 不携带所属表，无法唯一定位 → `metadata.object_kind_unsupported`，
///   并在文案里指路「读该表的 DDL」。**不拼装**：没有任何信息能保证拼出来的索引与
///   库里真正定义的索引一致（前缀长度、索引类型、表达式索引、可见性都可能缺失）。
/// - `TRIGGER`：本版不支持（`SHOW CREATE TRIGGER` 需要额外权限，见 docs）。
/// - `COLUMN` / `CATALOG` 等：种类用错了 → `metadata.object_kind_unsupported`。
pub(crate) async fn ddl(conn: &mut Conn, object: &ObjectRef) -> Result<Ddl> {
    check_ddl_kind(&object.kind)?;
    let (database, name) = resolve_object(conn, object).await?;
    let stored_kind = match object.kind {
        ObjectKind::Function => Some("FUNCTION"),
        ObjectKind::Procedure => Some("PROCEDURE"),
        ObjectKind::Trigger => Some("TRIGGER"),
        _ => None,
    };
    if let Some(statement) = stored_kind {
        return show_create(conn, statement, &database, &name).await;
    }
    let Some(table) = find_table_entry(conn, &database, &name).await? else {
        return Err(metadata_not_found(&database, &name));
    };
    if table.kind != object.kind {
        return Err(kind_not_applicable(
            &object.kind,
            &format!(
                "Read DDL ({database}.{} is {})",
                table.name,
                table.kind.as_str()
            ),
        ));
    }
    let statement = match table.kind {
        ObjectKind::Table => "TABLE",
        ObjectKind::View => "VIEW",
        ObjectKind::Sequence => "SEQUENCE",
        other => return Err(kind_not_applicable(&other, "Read DDL")),
    };
    show_create(conn, statement, &database, &table.name).await
}

/// `GetDdl` 支持的对象种类；其余种类显式分类，不退化成「拼一段文本」。
fn check_ddl_kind(kind: &ObjectKind) -> Result<()> {
    match kind {
        ObjectKind::Table
        | ObjectKind::View
        | ObjectKind::Sequence
        | ObjectKind::Function
        | ObjectKind::Procedure
        | ObjectKind::Trigger => Ok(()),
        ObjectKind::Index => Err(Error::invalid_argument(
            ErrorCode::METADATA_OBJECT_KIND_UNSUPPORTED,
            "MariaDB defines indexes in the owning table's CREATE TABLE statement. The object reference lacks the table name, so the index cannot be identified uniquely. Read the table DDL instead",
        )),
        ObjectKind::Schema => Err(unsupported_level(
            "MariaDB has no separate schema level and does not provide schema DDL",
        )),
        other => Err(kind_not_applicable(other, "Read DDL")),
    }
}

/// 执行 `SHOW CREATE <KIND> <库>.<对象>` 并读回原文。
///
/// `<KIND>` 只来自本模块的常量，库名/对象名一律按标识符引用（反引号 + 内部成对转义）。
pub(crate) async fn show_create(
    conn: &mut Conn,
    statement: &'static str,
    database: &str,
    name: &str,
) -> Result<Ddl> {
    let sql = format!(
        "SHOW CREATE {statement} {}.{}",
        quote_identifier(database),
        quote_identifier(name)
    );
    let rows: Vec<MyRow> = match conn.query::<MyRow, _>(sql).await {
        Ok(rows) => rows,
        Err(error) => return Err(ddl_error(error, database, name)),
    };
    let row = rows.first().ok_or_else(|| {
        Error::internal(format!(
            "MariaDB `SHOW CREATE {statement}` returned no rows for {database}.{name}"
        ))
    })?;
    // Stored-object results include sql_mode before the definition column.
    let index = if matches!(statement, "FUNCTION" | "PROCEDURE" | "TRIGGER") {
        2
    } else {
        1
    };
    if row.as_ref(index) == Some(&MyValue::NULL) {
        return Err(ddl_permission_denied(database, name));
    }
    let text = required_text(row, index, "Create")?;
    if text.trim().is_empty() {
        return Err(Error::internal(format!(
            "MariaDB `SHOW CREATE {statement}` returned blank DDL for {database}.{name}"
        )));
    }
    // 列错位的防线：定义列必须是 `CREATE ... <KIND> ...`。
    // 只看前 4096 个字符（视图的 ALGORITHM/DEFINER 前缀可能较长），避免大 DDL 复制。
    let head: String = text
        .chars()
        .take(4096)
        .collect::<String>()
        .to_ascii_uppercase();
    if !head.starts_with("CREATE ") || !head.contains(&format!(" {statement} ")) {
        return Err(Error::internal(format!(
            "MariaDB `SHOW CREATE {statement}` returned an unexpected definition for {database}.{name}"
        )));
    }
    Ok(Ddl::from_database(
        text,
        format!("SHOW CREATE {statement}（{database}.{name}）"),
    ))
}

/// `SHOW CREATE` 的服务端错误分类：权限 / 不存在各有明确错误码，其余走通用映射。
///
/// 与 `information_schema` 的可见性不同，`SHOW CREATE` 会**真的**报权限错误
/// （1142 / 1143 / 1044）：对象对当前账号存在但不可读时，这是唯一能说出「是权限，
/// 不是不存在」的回答。
fn ddl_error(error: mysql_async::Error, database: &str, name: &str) -> Error {
    let code = server_code(&error);
    match code {
        Some(1142 | 1143 | 1044 | 1227 | 1370) => {
            ddl_permission_denied(database, name).with_source(error)
        }
        Some(1146 | 1051 | 1049 | 1305 | 1360) => {
            metadata_not_found(database, name).with_source(error)
        }
        _ => map_error(error, "Failed to read MariaDB DDL"),
    }
}

fn ddl_permission_denied(database: &str, name: &str) -> Error {
    Error::new(
        ErrorCode::METADATA_PERMISSION_DENIED,
        ErrorCategory::PermissionDenied,
        format!(
            "The current connection cannot read DDL for {database}.{name}. The server denied metadata access"
        ),
    )
}

/// `information_schema.TABLES` 里找到的表/视图/序列。
pub(crate) struct FoundTable {
    /// 服务端给出的规范名（大小写以 `information_schema` 为准）。
    pub(crate) name: String,
    /// 映射后的种类（`BASE TABLE` / `VIEW` / `SEQUENCE` / 其它原文）。
    pub(crate) kind: ObjectKind,
    /// Native storage engine. Views have no engine.
    pub(crate) engine: Option<String>,
}

impl FoundTable {
    pub(crate) fn supports_atomic_writes(&self) -> bool {
        self.kind == ObjectKind::Table && self.engine.as_deref() == Some("InnoDB")
    }
}

/// 查询表/视图/序列是否存在，并给出它的种类。
///
/// 权限不足的对象在 `information_schema` 里不可见，因此这里表现为「不存在」：
/// 这是 MySQL 协议族的语义，不额外猜测权限（文档已说明）。
pub(crate) async fn find_table_entry(
    conn: &mut Conn,
    database: &str,
    name: &str,
) -> Result<Option<FoundTable>> {
    let row: Option<MyRow> = conn
        .exec_first(
            "SELECT TABLE_NAME, TABLE_TYPE, ENGINE FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
               AND BINARY TABLE_SCHEMA = BINARY ?
               AND (BINARY TABLE_NAME = BINARY ?
                    OR @@lower_case_table_names <> 0 AND BINARY LOWER(TABLE_NAME) = BINARY LOWER(?))
             ORDER BY TABLE_TYPE = 'TEMPORARY' DESC LIMIT 1",
            (database, name, database, name, name),
        )
        .await
        .map_err(|error| map_error(error, "Failed to check whether the MariaDB object exists"))?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(FoundTable {
        name: required_text(&row, 0, "TABLE_NAME")?,
        kind: table_kind(&required_text(&row, 1, "TABLE_TYPE")?),
        engine: optional_text(&row, 2),
    }))
}

/// 表数据域的对象不存在码（`mariadb.object_not_found`）。
///
/// 元数据浏览用 `metadata.object_not_found`（ADR 0019），表数据浏览/行编辑沿用
/// `mariadb.object_not_found`：两个域的错误码各自稳定，不因为复用实现而互换。
pub(crate) fn object_not_found(name: &str) -> Error {
    Error::not_found(
        crate::error::OBJECT_NOT_FOUND,
        format!("Table or View {name} does not exist"),
    )
}

fn required_text(row: &MyRow, index: usize, column: &'static str) -> Result<String> {
    row.get_opt::<String, _>(index)
        .ok_or_else(|| missing_column(column))?
        .map_err(|_| {
            Error::internal(format!(
                "MariaDB metadata column {column} is not the expected text type"
            ))
        })
}

fn optional_text(row: &MyRow, index: usize) -> Option<String> {
    row.get::<Option<String>, _>(index).flatten()
}

fn required_u64(row: &MyRow, index: usize, column: &'static str) -> Result<u64> {
    row.get::<Option<u64>, _>(index)
        .flatten()
        .ok_or_else(|| missing_column(column))
}

fn optional_u64(row: &MyRow, index: usize) -> Option<u64> {
    row.get::<Option<u64>, _>(index).flatten()
}

fn optional_i64(row: &MyRow, index: usize) -> Option<i64> {
    row.get::<Option<i64>, _>(index).flatten()
}

/// `information_schema` 的列必须存在；缺列说明查询与服务端版本不匹配。
fn missing_column(column: &'static str) -> Error {
    Error::internal(format!("MariaDB metadata is missing column {column}"))
}

/// 把 `information_schema.COLUMNS.COLUMN_DEFAULT` 映射为默认值。
///
/// MariaDB 把默认值放在 `COLUMN_DEFAULT` 的**文本**里（10.2.7 起字符串默认值带引号），
/// NULL 语义因此是文本层面的，三态可以直接区分：
///
/// - `COLUMN_DEFAULT` 是 SQL NULL：该列**没有**默认值（NOT NULL 且未写 DEFAULT）→
///   [`ColumnDefault::NoDefault`]；
/// - 文本 `NULL`（大小写不敏感）：默认值就是 SQL NULL → [`ColumnDefault::Null`]。
///   可空列即使没写 `DEFAULT NULL`，隐式默认值也是 NULL，MariaDB 同样报 `NULL` 文本——
///   这是数据库语义，不是驱动的推断；
/// - 其余文本：**未求值**的默认值 SQL 文本 → [`ColumnDefault::Expression`]。
///   驱动不去引号、不求值、不做大小写归一：`'x'`、`''`、`current_timestamp()` 都原样交付。
///
/// 实测（MariaDB 11.4，集成测试锁定）：`DEFAULT 'x'` → `'x'`，`DEFAULT ''` → `''`，
/// `DEFAULT NULL` 与「可空列无 DEFAULT」→ `NULL`，`NOT NULL` 无 DEFAULT → SQL NULL。
///
/// 例外：`AUTO_INCREMENT` 列的 `COLUMN_DEFAULT` 也是 SQL NULL，于是得到
/// [`ColumnDefault::NoDefault`]——正确，它的值来自序列，不是默认值。
fn column_default(raw: Option<&str>) -> ColumnDefault {
    match raw.map(str::trim) {
        None => ColumnDefault::NoDefault,
        Some(text) if text.eq_ignore_ascii_case("NULL") => ColumnDefault::Null,
        Some(text) => ColumnDefault::Expression(text.to_owned()),
    }
}

pub(crate) fn mysql_default(
    raw: Option<String>,
    data_type: &str,
    extra: &str,
    nullable: bool,
    no_backslash_escapes: bool,
) -> ColumnDefault {
    if extra.contains("VIRTUAL GENERATED") || extra.contains("STORED GENERATED") {
        return ColumnDefault::NoDefault;
    }
    let Some(raw) = raw else {
        return if nullable {
            ColumnDefault::Null
        } else {
            ColumnDefault::NoDefault
        };
    };
    let text = match data_type {
        _ if extra.contains("DEFAULT_GENERATED") => raw,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        | "date" | "time" | "datetime" | "timestamp" => {
            let escaped = if no_backslash_escapes {
                raw
            } else {
                raw.replace('\\', "\\\\").replace('\0', "\\0")
            };
            format!("'{}'", escaped.replace('\'', "''"))
        }
        "binary" | "varbinary" => format!("X'{raw}'"),
        _ => raw,
    };
    ColumnDefault::Expression(text)
}

/// `DATA_TYPE` + `COLUMN_TYPE` → 逻辑类型。
///
/// 与结果集映射（`value.rs::logical_type`）保持一致：
///
/// - `BOOLEAN` 在 MariaDB 里就是 `tinyint(1)`，按 `Integer{8}` 返回，不伪造成布尔；
/// - `TIMESTAMP` 保留墙上时间，声明 `with_time_zone = false`；
/// - `enum` / `set` / `geometry` / `bit` / `year` 等无法无损映射的类型走 `Unsupported`
///   并保留 `COLUMN_TYPE` 原文（含长度），不静默降级成字符串。
fn map_column_type(
    data_type: &str,
    original_type: &str,
    length: Option<u64>,
    precision: Option<u64>,
    scale: Option<i64>,
) -> ColumnType {
    let unsigned = original_type.to_ascii_lowercase().contains("unsigned");
    let bits = match data_type.to_ascii_lowercase().as_str() {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" | "integer" => 32,
        "bigint" => 64,
        _ => 0,
    };
    if bits > 0 {
        return ColumnType::Integer { bits, unsigned };
    }
    match data_type.to_ascii_lowercase().as_str() {
        "decimal" | "numeric" => ColumnType::Decimal {
            precision: precision.and_then(|value| u32::try_from(value).ok()),
            scale: scale.and_then(|value| i32::try_from(value).ok()),
        },
        "float" => ColumnType::Float { bits: 32 },
        "double" | "real" => ColumnType::Float { bits: 64 },
        "char" | "varchar" => ColumnType::Text {
            length: length.and_then(|value| u32::try_from(value).ok()),
        },
        "tinytext" | "text" | "mediumtext" | "longtext" => ColumnType::Text { length: None },
        "binary" | "varbinary" => ColumnType::Binary {
            length: length.and_then(|value| u32::try_from(value).ok()),
        },
        "tinyblob" | "blob" | "mediumblob" | "longblob" => ColumnType::Binary { length: None },
        "date" => ColumnType::Date,
        "time" => ColumnType::Time {
            with_time_zone: false,
        },
        "datetime" => ColumnType::DateTime,
        "timestamp" => ColumnType::Timestamp {
            with_time_zone: false,
        },
        "year" => ColumnType::Integer {
            bits: 16,
            unsigned: true,
        },
        "json" => ColumnType::Json,
        _ => ColumnType::Unsupported {
            type_name: original_type.to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_and_decimal_keep_shape() {
        assert_eq!(
            map_column_type("bigint", "bigint unsigned", None, Some(20), Some(0)),
            ColumnType::Integer {
                bits: 64,
                unsigned: true
            }
        );
        assert_eq!(
            map_column_type("decimal", "decimal(10,2)", None, Some(10), Some(2)),
            ColumnType::Decimal {
                precision: Some(10),
                scale: Some(2)
            }
        );
        // BOOLEAN 是 tinyint(1) 的别名：按整数返回，不伪造布尔。
        assert_eq!(
            map_column_type("tinyint", "tinyint(1)", None, Some(3), Some(0)),
            ColumnType::Integer {
                bits: 8,
                unsigned: false
            }
        );
    }

    #[test]
    fn column_default_uses_the_database_semantics() {
        // 有字面量默认值：原样透传（MariaDB 11.x 带引号），不求值、不去引号。
        assert_eq!(
            column_default(Some("'x'")),
            ColumnDefault::Expression("'x'".to_owned())
        );
        assert_eq!(
            column_default(Some("current_timestamp()")),
            ColumnDefault::Expression("current_timestamp()".to_owned())
        );
        // 默认空串是文本默认值，不是「没有默认值」。
        assert_eq!(
            column_default(Some("''")),
            ColumnDefault::Expression("''".to_owned())
        );
        // 文本 NULL = 默认值为 SQL NULL（可空列的隐式默认值同样是 NULL）。
        assert_eq!(column_default(Some("NULL")), ColumnDefault::Null);
        assert_eq!(column_default(Some(" null ")), ColumnDefault::Null);
        // SQL NULL = 明确没有默认值（NOT NULL 且未写 DEFAULT）。
        assert_eq!(column_default(None), ColumnDefault::NoDefault);
    }

    #[test]
    fn text_and_unknown_types_preserve_original_name() {
        assert_eq!(
            map_column_type("varchar", "varchar(64)", Some(64), None, None),
            ColumnType::Text { length: Some(64) }
        );
        assert_eq!(
            map_column_type("longtext", "longtext", Some(4_294_967_295), None, None),
            ColumnType::Text { length: None }
        );
        assert_eq!(
            map_column_type("enum", "enum('a','b')", Some(1), None, None),
            ColumnType::Unsupported {
                type_name: "enum('a','b')".to_owned()
            }
        );
    }

    /// 反引号引用：内部反引号成对转义；反引号/空格/中文按字面量。
    #[test]
    fn identifiers_are_quoted_with_doubled_backticks() {
        assert_eq!(quote_identifier("shop"), "`shop`");
        assert_eq!(quote_identifier("订单 库`x"), "`订单 库``x`");
        assert_eq!(quote_identifier("select"), "`select`");
    }

    #[test]
    fn table_type_maps_to_kinds() {
        assert_eq!(table_kind("BASE TABLE"), ObjectKind::Table);
        assert_eq!(table_kind("VIEW"), ObjectKind::View);
        assert_eq!(table_kind("SYSTEM VIEW"), ObjectKind::View);
        assert_eq!(table_kind("SEQUENCE"), ObjectKind::Sequence);
        assert_eq!(
            table_kind("TEMPORARY TABLE"),
            ObjectKind::Other("TEMPORARY TABLE".to_owned())
        );
    }

    #[test]
    fn catalog_target_distinguishes_layer_from_name() {
        let session_id = SessionId::new();
        let layer = ObjectRef {
            session_id,
            qualified_name: QualifiedName::new(None, None, ""),
            kind: ObjectKind::Catalog,
        };
        assert_eq!(catalog_target(&layer).unwrap(), None);
        let by_name = ObjectRef {
            session_id,
            qualified_name: QualifiedName::new(None, None, "shop"),
            kind: ObjectKind::Catalog,
        };
        assert_eq!(catalog_target(&by_name).unwrap().as_deref(), Some("shop"));
        let conflicting = ObjectRef {
            session_id,
            qualified_name: QualifiedName::new(Some("a".to_owned()), None, "b"),
            kind: ObjectKind::Catalog,
        };
        assert_eq!(
            catalog_target(&conflicting).unwrap_err().code(),
            ErrorCode::CONFIG_INVALID
        );
    }

    /// 1049 → 库不存在；1044/1142/1143 → 无权限；其它码不猜。
    #[test]
    fn probe_codes_map_to_metadata_errors() {
        assert_eq!(
            probe_error(Some(1049), "shop").unwrap().code(),
            ErrorCode::METADATA_OBJECT_NOT_FOUND
        );
        for code in [1044, 1142, 1143] {
            let error = probe_error(Some(code), "mysql").unwrap();
            assert_eq!(
                error.code(),
                ErrorCode::METADATA_PERMISSION_DENIED,
                "{code}"
            );
            assert_eq!(
                error.category(),
                sqarvo_common::ErrorCategory::PermissionDenied
            );
        }
        assert!(probe_error(None, "shop").is_none());
        assert!(probe_error(Some(1064), "shop").is_none());
    }

    #[test]
    fn column_kind_classification_is_explicit() {
        assert!(check_column_kind(&ObjectKind::Table).is_ok());
        assert!(check_column_kind(&ObjectKind::View).is_ok());
        assert_eq!(
            check_column_kind(&ObjectKind::Sequence).unwrap_err().code(),
            ErrorCode::METADATA_OBJECT_KIND_UNSUPPORTED
        );
        assert_eq!(
            check_column_kind(&ObjectKind::Schema).unwrap_err().code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
    }
}
