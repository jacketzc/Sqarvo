//! MariaDB 表数据浏览：主键升序 + 键集（keyset）游标（ADR 0017）。
//!
//! 分页 SQL 用**展开的字典序比较**（不用行构造器 `(a,b) > (?,?)`）：
//!
//! ```sql
//! SELECT `c1`,`c2` FROM `db`.`t`
//!  WHERE (`pk1` > ?1) OR (`pk1` = ?2 AND `pk2` > ?3)
//!  ORDER BY `pk1` ASC,`pk2` ASC
//!  LIMIT ?4
//! ```
//!
//! 选展开形式而不选行构造器，理由与注意点：
//!
//! - **索引与计划**：展开形式是 `InnoDB` 主键范围扫描的教科书形式，优化器稳定地
//!   使用 `range` 访问；行构造器在部分 MariaDB 版本/统计信息下会退化为全索引扫描，
//!   本版不赌版本差异。
//! - **NULL**：主键列 `NOT NULL` 是定义的一部分，因此不会出现「`NULL` 参与比较得
//!   `NULL`、整行被漏掉」三值逻辑陷阱；`rowid`/ctid 类近似定位同样不使用。
//! - **类型与排序规则**：值走 prepared statement 的二进制协议绑定，`DECIMAL` 以
//!   十进制文本、`DATETIME(6)` 以年月日时分秒微秒绑定，不经过 `f64`；字符串按**列
//!   自身的排序规则**比较，与 `ORDER BY` 用的是同一套规则，所以键集边界与排序一致。
//!   `CHAR` 的 PAD SPACE 语义对两边同样生效，不会造成跳行。
//! - **代价**：展开形式会重复绑定前缀列（n 列主键需要 n(n+1)/2 个参数）。主键列数
//!   在实际 schema 里很小，参数上限（65535）不是约束；换来的是可预测的执行计划。
//!
//! 仍然遵守两条硬约束：**值一律绑定**，只有标识符进入 SQL 文本（反引号引用、
//! 内部反引号翻倍）。
//!
//! #111 起 `BrowseOptions` 的四个维度都**下推**到 SQL（`supports_browse_sort_filter_total`
//! 为 true）：
//!
//! - `sort` → `ORDER BY`（多列，方向显式；无 sort 时仍是主键升序，键集游标不变）；
//! - `filter` → `WHERE`（只支持 AND，算子见 [`FilterOperator`]；值是占位符）；
//! - `offset` → `LIMIT ? OFFSET ?`（页码跳转；不保证跨页稳定，见 ADR 0022 §4）；
//! - `include_total` → `SELECT COUNT(*)`（`Exact`）或 `information_schema.TABLES.TABLE_ROWS`
//!   （`Estimate`，阈值见 [`EXACT_COUNT_MAX_ESTIMATED_ROWS`]）。
//!
//! 排序与筛选的列名只能来自 `GetColumns` 的白名单（大小写按数据库语义匹配），
//! 解析成功后才把**规范列名**拼进 SQL；客户端给的标识符文本永远不进 SQL。
//!
//! **只读连接不适用**：MariaDB 没有「以只读方式打开连接」的概念，连接参数里的
//! `read_only` 会被 `MariaDbConfig::from_params` 以 `config.invalid` 明确拒绝（不静默
//! 忽略），服务端也没有连接级只读开关。因此本驱动的浏览永远不会返回
//! `ReadOnlyReason::ConnectionReadOnly`：写的否决权来自表/视图本身（对象只读）与
//! 只读事务（`START TRANSACTION READ ONLY`，服务端 1792）。要限制某个账号的写权限，
//! 应使用数据库授权（`GRANT SELECT`），那种情况下写入会以服务端权限错误返回，
//! 不属于「连接只读」这一契约原因。

use async_trait::async_trait;
use futures_util::StreamExt;
use mysql_async::prelude::*;
use mysql_async::{Conn, Params, Value as MyValue};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{
    BrowseOptions, Cell, ColumnDefault, ColumnMeta, DriverSession, Filter, FilterOperator,
    InsertOutcome, InsertReport, InsertRow, InsertRowResult, InsertRowsRequest, MetadataProvider,
    ObjectKind, ObjectRef, PageRequest, PrimaryKey, QualifiedName, QueryWriteGuard, ReadOnlyReason,
    Row, RowChange, RowChangeCancel, RowChangeReport, RowChangeRequest, RowChangeResult, RowKey,
    RowOrder, SortDirection, SortKey, TableDataProvider, TablePage, TotalKind, Value,
    classify_rows_affected, invalid_change, no_primary_key, read_only_object,
    read_only_transaction,
};
use sqarvo_metadata::{decode_table_cursor, encode_table_cursor};

use sqarvo_driver_api::table_action::{ProtectedEditor, TableAction};

use crate::engine::{Engine, reserved_catalog, with_mysql_lock_timeout};
use crate::error::{is_query_interrupted, map_error};

/// 元数据域的对象不存在码 → 表数据域的对象不存在码。
///
/// 两个域复用同一份 `information_schema` 查询，但错误码各自稳定：元数据浏览用
/// `metadata.object_not_found`（ADR 0019），表数据浏览/行编辑沿用
/// `mariadb.object_not_found`。不翻译的话，表数据路径会因为复用元数据实现而悄悄换码。
fn table_data_not_found(error: Error) -> Error {
    if error.code() == ErrorCode::METADATA_OBJECT_NOT_FOUND {
        return Error::not_found(crate::error::OBJECT_NOT_FOUND, error.message().to_owned());
    }
    error
}
use crate::metadata;
use crate::session::MariaDbSession;
use crate::value::{map_columns, map_row};

/// 表数据请求。由 [`TableDataProvider`] 构造，交给会话任务执行。
pub(crate) enum TableDataRequest {
    Action {
        object: ObjectRef,
        action: TableAction,
        editors: Vec<ProtectedEditor>,
    },
    /// 浏览一页。
    Browse {
        object: ObjectRef,
        page: PageRequest,
        /// v0.2.3 浏览选项（ADR 0022）：offset / 排序 / 筛选 / 总数，全部下推到 SQL（#111）。
        options: BrowseOptions,
    },
    /// 提交一批行变更（ADR 0017：值全部走 prepared statement 绑定）。
    Apply {
        object: ObjectRef,
        changes: Vec<RowChange>,
        /// 取消令牌（ADR 0018）：只在行与行之间读取，取消方不取会话执行锁。
        cancel: RowChangeCancel,
        guard: Option<QueryWriteGuard>,
    },
    /// 插入一批新行（v0.2.2，#85）：列清单只含标识符，值全部走二进制协议绑定。
    Insert {
        object: ObjectRef,
        rows: Vec<InsertRow>,
        guard: Option<QueryWriteGuard>,
    },
}

/// 表数据回复，与 [`TableDataRequest`] 一一对应。
pub(crate) enum TableDataReply {
    Action,
    Page(TablePage),
    Report(RowChangeReport),
    InsertReport(InsertReport),
}

/// 会话任务看到的显式事务状态快照。
///
/// 行变更的原子性依赖它：没有事务时由驱动自己包一层；已有事务时用 `SAVEPOINT`
/// 让整批可回滚，同时**不**替调用方提交或回滚外层事务。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditTransaction {
    /// 没有打开的事务。
    None,
    /// 事务可用。
    Active {
        /// 只读事务：写入必须在发送 DML 前拒绝。
        read_only: bool,
    },
    /// 事务已被服务端回滚（死锁），只能回滚。
    Failed,
    /// 事务随连接丢失，提交结果未知。
    Lost,
}

/// 在会话任务（独占连接）上执行表数据请求。
pub(crate) async fn handle(
    conn: &mut Conn,
    control: &crate::session::ControlPlane,
    transaction: EditTransaction,
    request: TableDataRequest,
) -> Result<TableDataReply> {
    match request {
        TableDataRequest::Action {
            object,
            action,
            editors,
        } => {
            super::table_action::execute(conn, transaction, &object, action, &editors).await?;
            Ok(TableDataReply::Action)
        }
        TableDataRequest::Browse {
            object,
            page,
            options,
        } => Ok(TableDataReply::Page(
            browse(conn, control, &object, &page, &options).await?,
        )),
        TableDataRequest::Apply {
            object,
            changes,
            cancel,
            guard,
        } => Ok(TableDataReply::Report(
            apply(
                conn,
                transaction,
                &object,
                &changes,
                &cancel,
                guard.as_ref(),
            )
            .await?,
        )),
        TableDataRequest::Insert {
            object,
            rows,
            guard,
        } => Ok(TableDataReply::InsertReport(
            insert(conn, transaction, &object, &rows, guard.as_ref()).await?,
        )),
    }
}

#[async_trait]
impl TableDataProvider for MariaDbSession {
    async fn execute_table_action(&self, object: ObjectRef, action: TableAction) -> Result<()> {
        self.execute_guarded_table_action(object, action, Vec::new())
            .await
    }

    async fn table_action_is_independent(
        &self,
        object: ObjectRef,
        action: TableAction,
        editor: ProtectedEditor,
    ) -> Result<bool> {
        Ok(super::table_action::independent(&object, action, &editor))
    }

    async fn execute_guarded_table_action(
        &self,
        object: ObjectRef,
        action: TableAction,
        editors: Vec<ProtectedEditor>,
    ) -> Result<()> {
        match self
            .table_data_call(TableDataRequest::Action {
                object,
                action,
                editors,
            })
            .await?
        {
            TableDataReply::Action => Ok(()),
            _ => Err(Error::internal("Unexpected table action reply")),
        }
    }

    /// MariaDB 驱动已通过参数化 DML、影响行数核对与冲突检测测试（#47）。
    fn supports_row_edits(&self) -> bool {
        true
    }

    /// 行变更取消在行循环里检查令牌（ADR 0018）：`KILL QUERY` 会把语句打断在半路，
    /// 事务是否还可用取决于服务端与隔离级别，做不到「取消后外层事务仍可用」的确定语义。
    fn supports_row_change_cancellation(&self) -> bool {
        true
    }

    /// MariaDB 驱动能回传插入后的完整主键（`LAST_INSERT_ID()`，见 [`insert`]）。
    fn supports_row_insertion(&self) -> bool {
        true
    }

    /// 排序 / 筛选 / offset / 总数都下推到 SQL（#111，ADR 0022）。
    ///
    /// 声明为 true 的前提是它真的生效：`sort` → `ORDER BY`、`filter` → `WHERE`、
    /// `offset` → `LIMIT ... OFFSET`、`include_total` → `COUNT(*)` 或 `TABLE_ROWS`
    /// 估计（见 [`browse`]）。置 true 后前端才会提供排序/筛选入口。
    fn supports_browse_sort_filter_total(&self) -> bool {
        true
    }

    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        MetadataProvider::primary_key(self, object).await
    }

    async fn browse(
        &self,
        object: &ObjectRef,
        page: &PageRequest,
        options: &BrowseOptions,
    ) -> Result<TablePage> {
        metadata::validate_session(self.session_id(), object)?;
        match self
            .table_data_call(TableDataRequest::Browse {
                object: object.clone(),
                page: page.clone(),
                options: options.clone(),
            })
            .await?
        {
            TableDataReply::Page(page) => Ok(page),
            _ => Err(Error::internal(
                "The table data response type does not match the request",
            )),
        }
    }

    async fn apply_row_changes(
        &self,
        request: RowChangeRequest,
        cancel: &RowChangeCancel,
    ) -> Result<RowChangeReport> {
        metadata::validate_session(self.session_id(), &request.object)?;
        if request.object.kind != ObjectKind::Table {
            return Err(read_only_object());
        }
        let deferred = request.deferred_changes();
        let changes = request.effective_changes().to_vec();
        if changes.is_empty() {
            return Ok(RowChangeReport::default());
        }
        match self
            .table_data_call(TableDataRequest::Apply {
                object: request.object.clone(),
                changes,
                cancel: cancel.clone(),
                guard: request.query_guard,
            })
            .await?
        {
            TableDataReply::Report(mut report) => {
                report.deferred = deferred;
                Ok(report)
            }
            _ => Err(Error::internal(
                "The table data response type does not match the request",
            )),
        }
    }

    async fn insert_rows(&self, request: InsertRowsRequest) -> Result<InsertReport> {
        metadata::validate_session(self.session_id(), &request.object)?;
        if request.object.kind != ObjectKind::Table {
            return Err(read_only_object());
        }
        request.validate()?;
        let deferred = request.deferred_rows();
        let rows = request.effective_rows().to_vec();
        if rows.is_empty() {
            return Ok(InsertReport::default());
        }
        match self
            .table_data_call(TableDataRequest::Insert {
                object: request.object.clone(),
                rows,
                guard: request.query_guard,
            })
            .await?
        {
            TableDataReply::InsertReport(mut report) => {
                report.deferred = deferred;
                Ok(report)
            }
            _ => Err(Error::internal(
                "The table data response type does not match the request",
            )),
        }
    }
}

/// 估算行数超过它就改用 `information_schema.TABLES.TABLE_ROWS`，不再跑 `COUNT(*)`。
///
/// 依据：InnoDB 的 `COUNT(*)` 要扫一遍（主键或最小的二级索引），本机容器上 10 万行约
/// 数十毫秒，百万行级会到秒级——「打开表格」不该为此等待。取 10 万让常规业务表拿到
/// 精确总数，大表退回估计。估计值来自 `InnoDB` 采样统计，偏差可达数十个百分点，
/// 因此**始终**以 `TotalKind::Estimate` 返回，绝不冒称 `Exact`（ADR 0022 §1）。
const EXACT_COUNT_MAX_ESTIMATED_ROWS: u64 = 100_000;

async fn browse(
    conn: &mut Conn,
    control: &crate::session::ControlPlane,
    object: &ObjectRef,
    page: &PageRequest,
    options: &BrowseOptions,
) -> Result<TablePage> {
    let name = metadata::object_parts(object)?;
    let database = metadata::table_data_database(conn, object).await?;
    // `find_table` 同时给出服务端规范表名（大小写以 `information_schema` 为准），
    // 并用「不存在」表达权限不可见——与 GetColumns 的错误分类保持一致。
    let Some(table) = metadata::find_table_entry(conn, &database, name).await? else {
        return Err(metadata::object_not_found(name));
    };

    // 列元数据复用 #45 的 GetColumns 路径；SELECT 的列顺序与它完全一致，
    // 同时也是排序/筛选列名的白名单来源。
    let columns = metadata::columns(conn, object)
        .await
        .map_err(table_data_not_found)?;
    let primary_key = metadata::primary_key(conn, object)
        .await
        .map_err(table_data_not_found)?;
    let page_size = usize::try_from(page.effective_page_size()).unwrap_or(100);
    let qualified = format!(
        "{}.{}",
        quote_identifier(&database),
        quote_identifier(&table.name)
    );
    let read_only_reason = if object.kind == ObjectKind::Table
        && ((Engine::on(conn) == Engine::MySql && reserved_catalog(&database))
            || !table.supports_atomic_writes()
            || !no_temporary_shadow(conn, &qualified).await?)
    {
        Some(ReadOnlyReason::DriverUnsupported)
    } else {
        primary_key
            .is_empty()
            .then_some(ReadOnlyReason::NoPrimaryKey)
    };

    let offset = options.offset_or_zero();
    let token = page
        .page_token
        .as_deref()
        .filter(|token| !token.trim().is_empty());
    check_pagination(token, offset, &primary_key, options.has_requested_sort())?;

    // 排序与筛选先编译成「只含标识符与 `?`」的片段：任何非法列名都在发 SQL 之前
    // 变成 `config.invalid`，不让数据库报语法错，也保证客户端文本不进 SQL 文本。
    let filter = compile_filter(&columns, options.filter.as_ref())?;
    let order = compile_order(&columns, &primary_key, &options.sort)?;

    // 总数是独立查询，与取页在同一个会话执行锁内（ADR 0008 / 0022 §2），
    // 且**有界**（#127）：超时只放弃统计，本页照常取。
    let (total_rows, total_kind, total_skipped) = browse_total(
        conn,
        control,
        &database,
        &table.name,
        &qualified,
        &filter,
        options,
    )
    .await?;

    let query = PageQuery {
        object,
        qualified: &qualified,
        columns: &columns,
        primary_key: &primary_key,
        filter: &filter,
    }
    .compile(page_size, token, offset, order.as_deref())?;

    let mut collected = run_query(
        conn,
        &query.sql,
        query.params,
        columns.len(),
        query.collect_limit,
    )
    .await?;

    let has_more = !primary_key.is_empty() && collected.len() > page_size;
    collected.truncate(page_size);
    // offset 分页由调用方自己推进偏移量；再回一个键集游标会把两种分页方式混在一起，
    // 客户端无法判断该用哪个（ADR 0022：必须显式选一种）。
    let next_page_token = if has_more && offset == 0 && !options.has_requested_sort() {
        let last = collected.last().ok_or_else(|| {
            Error::internal("The table data cursor is missing the last row of the previous page")
        })?;
        Some(encode_table_cursor(
            object,
            &primary_key_values(last, &columns, &primary_key)?,
        )?)
    } else {
        None
    };

    // 排序不改变只读性：无主键表仍然只读（编辑定位依赖主键，ADR 0017 / 0022 §6）。
    let ordering = if primary_key.is_empty() {
        RowOrder::Unstable
    } else if options.has_requested_sort() {
        RowOrder::RequestedSort
    } else {
        RowOrder::PrimaryKeyAscending
    };

    Ok(TablePage {
        columns,
        rows: collected,
        next_page_token,
        has_more,
        read_only: read_only_reason.is_some(),
        read_only_reason,
        ordering,
        total_rows,
        total_kind,
        total_skipped,
    })
}

/// 双模分页与游标的前置校验（ADR 0022）。
///
/// rpc-server 已经校验过一次，驱动这里再校验一次：SPI 可以被其它调用方（测试、未来的
/// 本地 API）直接使用，规则不能只在一个入口成立。
///
/// - `offset` 与 `page_token` 互斥：必须显式选一种；
/// - 键集游标只描述「主键升序」的下一页，与 `sort` 并用会静默给出错页；
/// - 无主键表没有稳定顺序，既不签发也不接受游标（沿用 v0.2.2 语义）。
fn check_pagination(
    token: Option<&str>,
    offset: u64,
    primary_key: &PrimaryKey,
    has_sort: bool,
) -> Result<()> {
    if token.is_some() && offset > 0 {
        return Err(invalid_change(
            "Specify either offset to jump to a page or page_token to continue pagination",
        ));
    }
    if token.is_some() && has_sort {
        return Err(invalid_change(
            "The cursor tracks ascending primary key order only. Use offset to paginate in the requested sort order",
        ));
    }
    if token.is_some() && primary_key.is_empty() {
        return Err(invalid_change(
            "A table without a primary key has no stable ordering and cannot use page_token pagination",
        ));
    }
    Ok(())
}

/// 一次取页查询的编译上下文：元数据已解析，列白名单已就绪。
struct PageQuery<'a> {
    /// 用于校验游标归属（游标绑定对象）。
    object: &'a ObjectRef,
    /// 已引用的 `db`.`table`。
    qualified: &'a str,
    /// 列元数据（同时决定 SELECT 列表的顺序）。
    columns: &'a [ColumnMeta],
    /// 主键（键集条件与 `has_more` 判定都用它）。
    primary_key: &'a PrimaryKey,
    /// 编译后的筛选。
    filter: &'a CompiledFilter,
}

/// 编译好的取页语句：只有标识符与 `?`，参数按占位符顺序排列。
struct CompiledQuery {
    sql: String,
    params: Vec<MyValue>,
    /// 实际读取上限：有主键时 `page_size + 1`（多读一行判 `has_more`）。
    collect_limit: usize,
}

impl PageQuery<'_> {
    /// 拼 `SELECT ... [WHERE ...] [ORDER BY ...] LIMIT ? [OFFSET ?]`。
    ///
    /// 参数顺序必须与 SQL 里 `?` 的出现顺序一致：先键集（前缀列会重复绑定），
    /// 再筛选条件，最后 LIMIT / OFFSET。
    fn compile(
        &self,
        page_size: usize,
        token: Option<&str>,
        offset: u64,
        order: Option<&str>,
    ) -> Result<CompiledQuery> {
        let select = self
            .columns
            .iter()
            .map(|column| quote_identifier(&column.name))
            .collect::<Vec<_>>()
            .join(", ");
        let mut terms: Vec<String> = Vec::new();
        let mut params: Vec<MyValue> = Vec::new();
        if let Some(token) = token {
            let key = decode_table_cursor(token, self.object, self.primary_key.len())?;
            // 键集条件内部是 OR 组合，必须整体括号化后再与筛选条件 AND。
            terms.push(format!(
                "({})",
                keyset_condition(self.primary_key, &mut params, &key)?
            ));
        }
        terms.extend(self.filter.terms.iter().cloned());
        params.extend(self.filter.params.iter().cloned());

        let mut sql = format!("SELECT {select} FROM {}", self.qualified);
        if !terms.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&terms.join(" AND "));
        }
        if let Some(order) = order {
            sql.push_str(" ORDER BY ");
            sql.push_str(order);
        }

        // 有主键时多取一行判 `has_more`；无主键表沿用 v0.2.2 的「不提供继续语义」
        // （不签发游标，`has_more` 恒为 false），只交付一页预览。
        let collect_limit = if self.primary_key.is_empty() {
            page_size
        } else {
            page_size.saturating_add(1)
        };
        sql.push_str(" LIMIT ?");
        params.push(MyValue::Int(bind_limit(collect_limit)));
        if offset > 0 {
            // `LIMIT ? OFFSET ?` 与 `LIMIT offset,count` 等价，但参数顺序更不容易搞反。
            // offset 大时要扫描前面所有行（`InnoDB` 二级索引回表），成本见
            // docs/database/mariadb.md「大 offset 的成本」。
            sql.push_str(" OFFSET ?");
            params.push(MyValue::UInt(offset));
        }
        Ok(CompiledQuery {
            sql,
            params,
            collect_limit,
        })
    }
}

/// 执行一次分页查询并收集最多 `collect_limit` 行。
///
/// 有主键时传入 `page_size + 1`：多读的一行只用来判断 `has_more`，随后被截掉；
/// 无主键时传入 `page_size`。两种情况下 `LIMIT` 都已经在 SQL 里兜住行数，
/// 因此内存上限就是「一页行数 × 单格上限」。
async fn run_query(
    conn: &mut Conn,
    sql: &str,
    params: Vec<MyValue>,
    expected_columns: usize,
    collect_limit: usize,
) -> Result<Vec<Row>> {
    let mut result = conn
        .exec_iter(sql, Params::Positional(params))
        .await
        .map_err(|error| map_error(error, "Failed to execute the MariaDB table data query"))?;
    let protocol_columns = result.columns();
    let Some(protocol_columns) = protocol_columns.filter(|columns| !columns.is_empty()) else {
        return Err(Error::internal(
            "The MariaDB table query returned no result set",
        ));
    };
    let (_, plans) = map_columns(&protocol_columns);
    if plans.len() != expected_columns {
        return Err(Error::internal(
            "The MariaDB table result column count does not match the column metadata",
        ));
    }

    let mut stream = result
        .stream::<mysql_async::Row>()
        .await
        .map_err(|error| map_error(error, "Failed to read the MariaDB table data result set"))?
        .ok_or_else(|| Error::internal("The MariaDB table query returned no row stream"))?;

    let mut collected: Vec<Row> = Vec::with_capacity(collect_limit);
    while collected.len() < collect_limit {
        let Some(row) = stream
            .next()
            .await
            .transpose()
            .map_err(|error| map_error(error, "Failed to read the MariaDB table data row"))?
        else {
            break;
        };
        collected.push(map_row(&row, &plans));
    }
    // LIMIT 已经兜住行数，这里继续读到结束只是为了把结果集消费干净，
    // 避免下一条命令撞上未读完的游标。
    while stream
        .next()
        .await
        .transpose()
        .map_err(|error| map_error(error, "Failed to clear the MariaDB table data result set"))?
        .is_some()
    {}

    Ok(collected)
}

/// 编译后的筛选：每个元素是**不含 OR** 的条件表达式（条件之间按 AND 组合），
/// 只含白名单列名与 `?` 占位符。
#[derive(Debug, Default)]
struct CompiledFilter {
    /// 条件表达式，按请求顺序。
    terms: Vec<String>,
    /// 绑定参数，顺序与 `terms` 里 `?` 的出现顺序严格一致。
    params: Vec<MyValue>,
}

impl CompiledFilter {
    /// 是否没有任何条件。
    fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// 编译 `ORDER BY`：只在白名单命中后拼**规范列名**。
///
/// - 没有请求排序 → 主键升序（v0.2.2 行为，键集游标与它一一对应）；
/// - 没有主键且没有请求排序 → `None`：不编造 `ORDER BY`，顺序由引擎决定；
/// - 有请求排序 → 按给出顺序、方向由客户端显式给出。
///
/// **不**在末尾追加主键兜底排序：ADR 0022 §4 已写明「排序列有重复值时 offset 分页
/// 可能拆页或漏行」，暗加排序会让界面看起来稳定、实际只是换了并列行的相对位置，
/// 反而掩盖了这个必须如实展示的事实。
fn compile_order(
    columns: &[ColumnMeta],
    primary_key: &PrimaryKey,
    sort: &[SortKey],
) -> Result<Option<String>> {
    if sort.is_empty() {
        if primary_key.is_empty() {
            return Ok(None);
        }
        return Ok(Some(
            primary_key
                .column_names()
                .iter()
                .map(|column| format!("{} ASC", quote_identifier(column)))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    let mut keys = Vec::with_capacity(sort.len());
    for key in sort {
        let column = resolve_column(columns, &key.column).ok_or_else(|| {
            invalid_change(format!(
                "Sort column {} does not exist. Use a column name returned by GetColumns",
                key.column.as_str()
            ))
        })?;
        let direction = match key.direction {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        keys.push(format!("{} {direction}", quote_identifier(column)));
    }
    Ok(Some(keys.join(", ")))
}

/// 编译筛选：列名走白名单，值一律进 `params`。
///
/// v0.2.3 只支持 AND（ADR 0022），因此每个条件编译成一个独立表达式，由调用方
/// 用 `AND` 连接；这样键集条件（内部含 OR）与筛选条件组合时也不会串味。
///
/// 拒绝的情形（都在发送 SQL 之前，`config.invalid` / `capability.unsupported`）：
///
/// - 列名不在 `GetColumns` 白名单里；
/// - 比较算子缺少值（`IS NULL` / `IS NOT NULL` 忽略值，其余必须给）；
/// - 比较算子的值是 SQL `NULL`：`x = NULL` 恒为未知，静默返回空页会误导用户；
///   空值比较必须用 `IS NULL` / `IS NOT NULL`；
/// - 值类型无法绑定（`Array` / `Unsupported`，见 [`bind_cell`]）。
fn compile_filter(columns: &[ColumnMeta], filter: Option<&Filter>) -> Result<CompiledFilter> {
    let mut compiled = CompiledFilter::default();
    let Some(filter) = filter else {
        return Ok(compiled);
    };
    for condition in &filter.conditions {
        let column = resolve_column(columns, &condition.column).ok_or_else(|| {
            invalid_change(format!(
                "Filter column {} does not exist. Use a column name returned by GetColumns",
                condition.column.as_str()
            ))
        })?;
        let quoted = quote_identifier(column);
        let term = match condition.operator {
            FilterOperator::IsNull => format!("{quoted} IS NULL"),
            FilterOperator::IsNotNull => format!("{quoted} IS NOT NULL"),
            other => {
                let value = condition.value.as_ref().ok_or_else(|| {
                    invalid_change(format!(
                        "The filter for column {column} is missing a comparison value"
                    ))
                })?;
                if matches!(value, Value::Null) {
                    return Err(invalid_change(format!(
                        "The comparison value for column {column} cannot be NULL. Use IS NULL or IS NOT NULL"
                    )));
                }
                let operator = match other {
                    FilterOperator::Eq => "=",
                    FilterOperator::Ne => "<>",
                    FilterOperator::Lt => "<",
                    FilterOperator::Le => "<=",
                    FilterOperator::Gt => ">",
                    FilterOperator::Ge => ">=",
                    FilterOperator::Like => "LIKE",
                    // 上面两支已单独处理。
                    FilterOperator::IsNull | FilterOperator::IsNotNull => {
                        unreachable!("NULL predicates do not perform value comparisons")
                    }
                };
                // 参数化绑定：LIKE 的 `%` / `_` 按 MariaDB 语义解释（字面量用 `\%` /
                // `\_`），驱动不改写匹配串，也不把它拼进 SQL 文本。
                compiled.params.push(bind_cell(value)?);
                format!("{quoted} {operator} ?")
            }
        };
        compiled.terms.push(term);
    }
    Ok(compiled)
}

/// 计算 `include_total` 的总数，返回（行数, 可信程度）。
///
/// 三态自洽（ADR 0022 §1）：
///
/// - 未请求 → `(None, Unknown)`，**不**给任何数字；
/// - 带筛选 → `COUNT(*)` + `Exact`：`TABLE_ROWS` 是整表行数，反映不了筛选后的结果，
///   拿它当筛选后的总数就是编数字；
/// - 无筛选且 `InnoDB` 估算 ≤ [`EXACT_COUNT_MAX_ESTIMATED_ROWS`] → `COUNT(*)` + `Exact`；
/// - 无筛选且估算更大 → `TABLE_ROWS` + `Estimate`（统计信息，偏差可达数十个百分点）。
///
/// 视图在 `information_schema.TABLES` 里 `TABLE_ROWS` 为 NULL，因此永远走精确计数。
async fn browse_total(
    conn: &mut Conn,
    control: &crate::session::ControlPlane,
    database: &str,
    table: &str,
    qualified: &str,
    filter: &CompiledFilter,
    options: &BrowseOptions,
) -> Result<(Option<u64>, TotalKind, bool)> {
    if !options.include_total {
        return Ok((None, TotalKind::Unknown, false));
    }
    if filter.is_empty()
        && let Some(estimate) = table_row_estimate(conn, database, table).await?
        && estimate > EXACT_COUNT_MAX_ESTIMATED_ROWS
    {
        return Ok((Some(estimate), TotalKind::Estimate, false));
    }
    count_rows(
        conn,
        control,
        qualified,
        filter,
        options.effective_total_timeout(),
    )
    .await
}

/// `SELECT COUNT(*)`：与取页共用同一份筛选条件，因此总数与页内容始终自洽；**有界**（#127）。
///
/// 超时到点不报错，而是用本驱动既有的取消通道（另一条控制连接 `KILL QUERY`）打断
/// 这一条计数语句，再把它读到结束——语句不会留在服务端（`PROCESSLIST` 可验证），
/// 连接也不会停在「结果集读到一半」的状态。随后返回 `(None, Unknown, true)`：
/// 「请求了但没统计完」，界面显示「已跳过统计」。
///
/// 若未能确认取消，则退役物理会话并返回错误。
async fn count_rows(
    conn: &mut Conn,
    control: &crate::session::ControlPlane,
    qualified: &str,
    filter: &CompiledFilter,
    timeout: std::time::Duration,
) -> Result<(Option<u64>, TotalKind, bool)> {
    let mut sql = format!("SELECT COUNT(*) FROM {qualified}");
    if !filter.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filter.terms.join(" AND "));
    }
    // 先 pin 住查询 future 再套超时：`tokio::time::timeout` 超时会 drop 传入的 future，
    // 而 mysql_async 的连接在语句跑到一半时被 drop 会留下只读了一半的结果集。这里
    // 传 `&mut`，超时后仍能先把 KILL 发出去、再把同一个 future 读到结束。
    let mut query = std::pin::pin!(
        conn.exec_first::<u64, _, _>(&sql, Params::Positional(filter.params.clone()))
    );
    match tokio::time::timeout(timeout, query.as_mut()).await {
        Ok(Ok(Some(count))) => Ok((Some(count), TotalKind::Exact, false)),
        Ok(Ok(None)) => Err(Error::internal("COUNT(*) returned no result")),
        Ok(Err(error)) => Err(map_error(error, "Failed to count MariaDB table rows")),
        Err(_elapsed) => {
            control.kill_query().await?;
            // 读掉被中断语句的结果：正常是 1317（查询被中断）。
            match control.settle_killed(query.as_mut()).await? {
                Ok(_) => {}
                Err(error) => {
                    if !is_query_interrupted(&error) {
                        let failure = map_error(error, "MariaDB row count cleanup failed");
                        tracing::warn!(code = %failure.code(), "MariaDB returned an error other than query interruption during count timeout cleanup");
                    }
                }
            }
            tracing::warn!(
                ?timeout,
                "MariaDB exact row count timed out. Returning the page without a count"
            );
            Ok((None, TotalKind::Unknown, true))
        }
    }
}

/// 读 `information_schema.TABLES.TABLE_ROWS`（`InnoDB` 估计值；视图为 NULL）。
async fn table_row_estimate(conn: &mut Conn, database: &str, table: &str) -> Result<Option<u64>> {
    let rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT TABLE_ROWS FROM information_schema.TABLES \
             WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?",
            (database, table),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read the MariaDB table row count estimate"))?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    // `TABLE_ROWS` 对视图 / 统计信息尚未生成的对象是 NULL：不猜 0，交给精确计数。
    Ok(row.get::<Option<u64>, _>(0).flatten())
}

/// 字典序展开条件：`(p1 > ?) OR (p1 = ? AND p2 > ?) OR ...`。
///
/// 参数按 SQL 里 `?` 出现的顺序推入（前缀列会重复绑定），与占位符严格对应。
fn keyset_condition(
    primary_key: &PrimaryKey,
    params: &mut Vec<MyValue>,
    key: &[Value],
) -> Result<String> {
    if key.len() != primary_key.len() || key.is_empty() {
        return Err(Error::internal(
            "Primary key value does not match primary key definition",
        ));
    }
    let names = primary_key.column_names();
    let mut terms = Vec::with_capacity(names.len());
    for index in 0..names.len() {
        let mut parts = Vec::with_capacity(index + 1);
        for prefix_index in 0..index {
            parts.push(format!("{} = ?", quote_identifier(names[prefix_index])));
            params.push(bind_value(&key[prefix_index])?);
        }
        parts.push(format!("{} > ?", quote_identifier(names[index])));
        params.push(bind_value(&key[index])?);
        terms.push(format!("({})", parts.join(" AND ")));
    }
    Ok(terms.join(" OR "))
}

/// `LIMIT` 的绑定值。
///
/// 一行也不取是合法输入（`page_size` 归一化后不会是 0，但这里不制造溢出）：
/// 超过 `i64::MAX` 的页大小直接钳到 `i64::MAX`，服务端会当超大上限处理。
fn bind_limit(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

// ---------------------------------------------------------------------------
// 行编辑（ADR 0017）
// ---------------------------------------------------------------------------

/// 提交一批行变更：prepared statement 绑定参数 + 影响行数核对 + 事务包裹。
///
/// 原子性：
///
/// - 没有显式事务 → `START TRANSACTION` 包住整批，全部成功才 `COMMIT`，
///   任何执行期错误（SQL、约束、IO）都 `ROLLBACK`；
/// - 已有显式事务 → 用 `SAVEPOINT` 包住整批，失败时回到保存点，
///   **不**替调用方结束外层事务。
///
/// 逐行冲突（目标行不存在 / 影响行数不符）不中断批次：ADR 0017 要求
/// 「单行失败不吞掉整批结果」，冲突以逐行结果返回；整批回滚只用于执行期错误。
///
/// 取消（ADR 0018）在**行边界**生效：`execute_plan` 在每条变更前读一次取消令牌，
/// 置位后返回已执行条数，两条分支都整批回滚（自动提交 → `ROLLBACK`；事务模式 →
/// `ROLLBACK TO SAVEPOINT`，外层事务保持可用）。不用 `KILL QUERY`：它会把语句打断在
/// 半路，事务是否存活取决于服务端状态，做不到「事务仍可用」的确定语义。
async fn apply(
    conn: &mut Conn,
    transaction: EditTransaction,
    object: &ObjectRef,
    changes: &[RowChange],
    cancel: &RowChangeCancel,
    guard: Option<&QueryWriteGuard>,
) -> Result<RowChangeReport> {
    let batch = WriteBatch::start(conn, transaction, "sqarvo_row_changes").await?;
    let result = async {
        let target = lock_write_target(conn, object, None).await?;
        if let Some(guard) = guard {
            crate::query_edit::verify(conn, &guard.target, &target).await?;
        }
        let (columns, primary_key) = write_columns(conn, &target.object).await?;
        if primary_key.is_empty() {
            return Err(no_primary_key());
        }
        if Engine::on(conn) == Engine::MySql {
            let flags = target.column_flags(conn).await?;
            for change in changes {
                if let RowChange::Update { changes, .. } = change {
                    for assignment in changes {
                        if flags.iter().any(|(name, flags)| {
                            flags.generated && name.eq_ignore_ascii_case(&assignment.column)
                        }) || resolve_column_meta(&columns, &assignment.column).is_some_and(
                            |column| {
                                matches!(
                                    column.column_type,
                                    sqarvo_driver_api::ColumnType::Unsupported { .. }
                                )
                            },
                        ) {
                            return Err(Error::failed_precondition(
                                ErrorCode::TABLE_DATA_READ_ONLY,
                                "Generated columns and unsupported native types are read-only",
                            ));
                        }
                    }
                }
            }
        }
        let plan = EditPlan::guarded(&target.qualified, &columns, &primary_key, changes, guard)?;
        execute_plan(conn, &plan, cancel).await
    }
    .await;
    match result {
        Ok(execution) if execution.cancelled => {
            batch.rollback(conn).await?;
            Ok(execution.into_cancelled_report())
        }
        Ok(execution) => {
            batch.finish(conn).await?;
            Ok(execution.into_report())
        }
        Err(error) => Err(batch.abort(conn, error).await),
    }
}

/// The SQL issued by the batch owns either a transaction or an outer
/// transaction's savepoint. Only an acknowledged rollback yields a receipt.
enum WriteBatch {
    Transaction,
    Savepoint(&'static str),
}

impl WriteBatch {
    async fn start(
        conn: &mut Conn,
        transaction: EditTransaction,
        savepoint: &'static str,
    ) -> Result<Self> {
        if Engine::on(conn) == Engine::MySql
            && matches!(
                transaction,
                EditTransaction::None | EditTransaction::Active { read_only: false }
            )
        {
            verify_mysql_strict_mode(conn).await?;
        }
        match transaction {
            EditTransaction::Failed => Err(transaction_failed()),
            EditTransaction::Lost => Err(transaction_lost()),
            EditTransaction::Active { read_only: true } => Err(read_only_transaction()),
            EditTransaction::Active { read_only: false } => {
                conn.query_drop(format!("SAVEPOINT {savepoint}"))
                    .await
                    .map_err(|error| {
                        map_error(error, "Failed to create the MariaDB table data savepoint")
                    })?;
                Ok(Self::Savepoint(savepoint))
            }
            EditTransaction::None => {
                crate::query_edit::verify_autocommit(conn).await?;
                conn.query_drop("START TRANSACTION")
                    .await
                    .map_err(|error| {
                        map_error(error, "Failed to start the MariaDB table data transaction")
                    })?;
                Ok(Self::Transaction)
            }
        }
    }

    async fn finish(&self, conn: &mut Conn) -> Result<()> {
        let sql = match self {
            Self::Transaction => "COMMIT AND NO CHAIN NO RELEASE".to_owned(),
            Self::Savepoint(name) => format!("RELEASE SAVEPOINT {name}"),
        };
        if let Err(error) = conn.query_drop(sql).await {
            return Err(self
                .abort(
                    conn,
                    map_error(error, "Failed to finish the MariaDB table data batch"),
                )
                .await);
        }
        Ok(())
    }

    async fn rollback(&self, conn: &mut Conn) -> Result<()> {
        let sql = match self {
            Self::Transaction => "ROLLBACK AND NO CHAIN NO RELEASE".to_owned(),
            Self::Savepoint(name) => format!("ROLLBACK TO SAVEPOINT {name}"),
        };
        conn.query_drop(sql).await.map_err(rollback_error)?;
        let outcome = check_rollback_ack(conn);
        if let Self::Savepoint(name) = self {
            conn.query_drop(format!("RELEASE SAVEPOINT {name}"))
                .await
                .map_err(rollback_error)?;
        }
        outcome
    }

    async fn abort(&self, conn: &mut Conn, error: Error) -> Error {
        // MariaDB has already rolled back on deadlock, including any savepoint.
        if error.code() == crate::error::DEADLOCK {
            return error;
        }
        self.rollback(conn).await.err().unwrap_or(error)
    }
}

/// MariaDB can acknowledge ROLLBACK with a warning for non-transactional effects.
pub(crate) fn check_rollback_ack(conn: &Conn) -> Result<()> {
    if conn.get_warnings() == 0 {
        Ok(())
    } else {
        Err(unconfirmed_rollback())
    }
}

pub(crate) fn unconfirmed_rollback() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_FAILED,
        "MariaDB did not confirm a complete rollback. Non-transactional changes may remain",
    )
}

fn rollback_error(error: mysql_async::Error) -> Error {
    let mapped = map_error(error, "Failed to roll back the MariaDB table data batch");
    if mapped.category() == sqarvo_common::ErrorCategory::Unavailable {
        return transaction_lost().with_source(mapped);
    }
    unconfirmed_rollback().with_source(mapped)
}

/// MariaDB 11.2 and later expose temporary tables in `information_schema.TABLES`,
/// where the lookup prefers the temporary match. Older versions need a native
/// open to distinguish the persistent table from a session's temporary shadow.
pub(super) async fn no_temporary_shadow(conn: &mut Conn, qualified: &str) -> Result<bool> {
    if conn.server_version() >= (11, 2, 0) {
        return Ok(true);
    }
    let sql = format!("SHOW CREATE TABLE {qualified}");
    let sql = if Engine::on(conn) == Engine::MariaDb {
        format!("SET STATEMENT lock_wait_timeout=5 FOR {sql}")
    } else {
        sql
    };
    let row: Option<mysql_async::Row> = with_mysql_lock_timeout(conn, 5, async |conn| {
        conn.query_first(sql)
            .await
            .map_err(|error| map_error(error, "Failed to verify the table type"))
    })
    .await?;
    Ok(row
        .and_then(|row| row.get_opt::<String, _>(1))
        .and_then(std::result::Result::ok)
        .is_some_and(|ddl| ddl.starts_with("CREATE TABLE ")))
}

pub(super) struct WriteTarget {
    pub(super) object: ObjectRef,
    pub(super) qualified: String,
}

/// Take a transaction-duration metadata lock on the actual dispatch target
/// before looking up its engine or compiling DML. An ALTER already in flight
/// completes before this read, or waits until this transaction ends.
pub(super) async fn lock_write_target(
    conn: &mut Conn,
    object: &ObjectRef,
    insert_rows: Option<&[InsertRow]>,
) -> Result<WriteTarget> {
    let name = metadata::object_parts(object)?;
    let database = metadata::table_data_database(conn, object).await?;
    let engine = Engine::on(conn);
    if engine == Engine::MySql && reserved_catalog(&database) {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "Managed writes are unavailable for MySQL system catalogs",
        ));
    }
    let qualified = format!("{}.{}", quote_identifier(&database), quote_identifier(name));
    let sql = match engine {
        Engine::MariaDb => {
            format!("SET STATEMENT lock_wait_timeout=5 FOR SELECT 1 FROM {qualified} LIMIT 0")
        }
        Engine::MySql => {
            format!("SELECT /*+ SET_VAR(lock_wait_timeout=5) */ 1 FROM {qualified} LIMIT 0")
        }
    };
    let lock = conn.query_drop(sql).await;
    if let Err(error) = lock {
        if let Some(rows) = insert_rows
            && matches!(crate::error::server_code(&error), Some(1142 | 1143))
        {
            lock_insert_only_target(conn, object, &qualified, rows).await?;
        } else {
            return Err(map_error(error, "Failed to lock the table data target"));
        }
    }
    let table = metadata::find_table_entry(conn, &database, name)
        .await?
        .ok_or_else(|| metadata::object_not_found(name))?;
    if !table.supports_atomic_writes() || !no_temporary_shadow(conn, &qualified).await? {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "Controlled MariaDB table data writes require a persistent InnoDB base table",
        ));
    }
    // Use the canonical identity both for the proof and for the SQL dispatched
    // under the metadata lock. The request may omit or alias the catalog.
    Ok(WriteTarget {
        object: ObjectRef {
            session_id: object.session_id,
            qualified_name: QualifiedName::new(Some(database.clone()), None, &table.name),
            kind: table.kind,
        },
        qualified: format!(
            "{}.{}",
            quote_identifier(&database),
            quote_identifier(&table.name)
        ),
    })
}

impl WriteTarget {
    async fn column_flags(&self, conn: &mut Conn) -> Result<Vec<(String, ColumnFlags)>> {
        let name = &self.object.qualified_name;
        let catalog = name
            .catalog
            .as_deref()
            .ok_or_else(|| Error::internal("The write target is missing its catalog"))?;
        column_flags(conn, catalog, &name.name).await
    }
}

// EXPLAIN opens the insert target under transaction-duration MDL using INSERT
// privileges without writing rows or firing triggers. The normal engine check
// and insert plan compilation still run after this lock.
async fn lock_insert_only_target(
    conn: &mut Conn,
    object: &ObjectRef,
    qualified: &str,
    rows: &[InsertRow],
) -> Result<()> {
    let requested = rows.iter().flat_map(|row| &row.values).next();
    let shape = if let Some(change) = requested {
        let columns = metadata::columns(conn, object)
            .await
            .map_err(table_data_not_found)?;
        let column = resolve_column(&columns, &change.column)
            .ok_or_else(|| invalid_change("Insert references a nonexistent column"))?;
        format!("({}) VALUES (NULL)", quote_identifier(column))
    } else {
        "() VALUES ()".to_owned()
    };
    let sql = format!("EXPLAIN INSERT INTO {qualified} {shape}");
    let sql = if Engine::on(conn) == Engine::MariaDb {
        format!("SET STATEMENT lock_wait_timeout=5 FOR {sql}")
    } else {
        sql
    };
    with_mysql_lock_timeout(conn, 5, async |conn| {
        conn.query_drop(sql)
            .await
            .map_err(|error| map_error(error, "Failed to lock the insert target"))
    })
    .await
}

async fn verify_mysql_strict_mode(conn: &mut Conn) -> Result<()> {
    let settings: Option<(String, bool)> = conn
        .query_first("SELECT @@SESSION.sql_mode, @@SESSION.sql_notes")
        .await
        .map_err(|error| map_error(error, "Failed to read MySQL write settings"))?;
    if settings.is_some_and(|(mode, notes)| {
        notes
            && mode
                .split(',')
                .any(|flag| matches!(flag, "STRICT_ALL_TABLES" | "STRICT_TRANS_TABLES"))
    }) {
        Ok(())
    } else {
        Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "Managed MySQL writes require strict SQL mode and SQL notes",
        ))
    }
}

/// Strict mode still acknowledges some lossy conversions with diagnostics.
/// Read the statement's warning count before any other command can replace it.
fn mysql_write_diagnostic(engine: Engine, warnings: u16) -> Option<Error> {
    (engine == Engine::MySql && warnings != 0).then(|| {
        Error::invalid_argument(
            ErrorCode::TABLE_DATA_TRUNCATED_VALUE,
            "MySQL reported a diagnostic during the write. The batch cannot be confirmed without preserving the input values",
        )
    })
}

async fn write_columns(
    conn: &mut Conn,
    object: &ObjectRef,
) -> Result<(Vec<ColumnMeta>, PrimaryKey)> {
    let columns = metadata::columns(conn, object)
        .await
        .map_err(table_data_not_found)?;
    let primary_key = metadata::primary_key(conn, object)
        .await
        .map_err(table_data_not_found)?;
    Ok((columns, primary_key))
}

/// 一批变更的执行结果：逐行结果 + 是否在行边界被取消。
struct PlanExecution {
    /// 已执行的行结果；被取消时仍然保留，仅用于取 `executed_changes`。
    results: Vec<RowChangeResult>,
    /// 是否因取消而提前结束。
    cancelled: bool,
}

impl PlanExecution {
    /// 未取消：逐行结果原样上报。
    fn into_report(self) -> RowChangeReport {
        RowChangeReport {
            results: self.results,
            deferred: 0,
            cancelled: false,
            executed_changes: 0,
        }
    }

    /// 已取消：已执行的行都被回滚，结果清空，只留进度计数。
    fn into_cancelled_report(self) -> RowChangeReport {
        RowChangeReport {
            results: Vec::new(),
            deferred: 0,
            cancelled: true,
            executed_changes: self.results.len(),
        }
    }
}

/// 编译后的一批行变更：按连续相同 SQL 分组，组内复用同一个 prepared statement。
struct EditPlan {
    groups: Vec<EditGroup>,
}

/// 一组共用同一 SQL 骨架的变更（同一批编辑通常改同样的列）。
struct EditGroup {
    /// 只有标识符（已引用/转义）与 `?` 占位符，没有任何值。
    sql: String,
    rows: Vec<EditRow>,
}

/// 单行变更的绑定参数与期望影响行数。
struct EditRow {
    /// 请求内的下标，用于把结果映射回 `updates` / `deletes` 的顺序。
    index: usize,
    params: Vec<MyValue>,
    expected: u64,
    compare: Option<OriginalRow>,
}

struct OriginalRow {
    sql: String,
    keys: Vec<MyValue>,
    values: Vec<Value>,
}

impl OriginalRow {
    async fn conflict(&self, conn: &mut Conn) -> Result<Option<sqarvo_driver_api::ChangeOutcome>> {
        use sqarvo_driver_api::ChangeOutcome;
        let row: Option<mysql_async::Row> = conn
            .exec_first(&self.sql, Params::Positional(self.keys.clone()))
            .await
            .map_err(|error| {
                map_error(error, "Failed to lock and compare the original MariaDB row")
            })?;
        let Some(row) = row else {
            return Ok(Some(ChangeOutcome::RowNotFound));
        };
        let (_, plans) = map_columns(row.columns_ref());
        let actual = map_row(&row, &plans);
        let matches = actual.len() == self.values.len()
            && actual
                .iter()
                .zip(&self.values)
                .all(|(cell, expected)| !cell.truncated && cell.value == *expected);
        Ok((!matches).then_some(ChangeOutcome::Conflict {
            expected: 1,
            actual: 0,
        }))
    }
}

impl EditPlan {
    fn guarded(
        qualified: &str,
        columns: &[ColumnMeta],
        primary_key: &PrimaryKey,
        changes: &[RowChange],
        guard: Option<&QueryWriteGuard>,
    ) -> Result<Self> {
        let mut groups: Vec<EditGroup> = Vec::new();
        if let Some(guard) = guard {
            guard.validate(changes)?;
        }
        for (index, change) in changes.iter().enumerate() {
            let (sql, params, expected) = compile(qualified, columns, primary_key, change, index)?;
            let compare = guard
                .map(|guard| {
                    let originals = &guard.originals[index];
                    let select = originals
                        .iter()
                        .map(|original| quote_identifier(&original.column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    Ok::<_, Error>(OriginalRow {
                        sql: format!(
                            "SELECT {select} FROM {qualified} WHERE {} FOR UPDATE",
                            key_condition(primary_key)
                        ),
                        keys: change
                            .key()
                            .values
                            .iter()
                            .map(bind_cell)
                            .collect::<Result<Vec<_>>>()?,
                        values: originals
                            .iter()
                            .map(|original| original.value.clone())
                            .collect(),
                    })
                })
                .transpose()?;
            let row = EditRow {
                index,
                params,
                expected,
                compare,
            };
            match groups.last_mut() {
                Some(group) if group.sql == sql => group.rows.push(row),
                _ => groups.push(EditGroup {
                    sql,
                    rows: vec![row],
                }),
            }
        }
        Ok(Self { groups })
    }
}

async fn execute_plan(
    conn: &mut Conn,
    plan: &EditPlan,
    cancel: &RowChangeCancel,
) -> Result<PlanExecution> {
    let engine = Engine::on(conn);
    let total: usize = plan.groups.iter().map(|group| group.rows.len()).sum();
    let mut results = Vec::with_capacity(total);
    for group in &plan.groups {
        // 命中同一 SQL 骨架的连续变更复用同一个 prepared statement（二进制协议绑定）。
        let statement = conn.prep(&group.sql).await.map_err(|error| {
            map_error(error, "Failed to prepare the MariaDB row change statement")
        })?;
        for row in &group.rows {
            // 每条**之前**检查一次取消令牌（ADR 0018）：置位后不再执行后续变更，
            // 已执行的行由调用方整批回滚——取消只在行边界生效。
            if cancel.is_cancelled() {
                return Ok(PlanExecution {
                    results,
                    cancelled: true,
                });
            }
            if let Some(original) = &row.compare
                && let Some(outcome) = original.conflict(conn).await?
            {
                results.push(RowChangeResult {
                    index: row.index,
                    outcome,
                });
                continue;
            }
            let result = conn
                .exec_iter(&statement, Params::Positional(row.params.clone()))
                .await
                .map_err(|error| {
                    map_read_only(map_error(error, "Failed to apply MariaDB row changes"))
                })?;
            let affected = result.affected_rows();
            let diagnostics = result.warnings();
            drop(result);
            if let Some(error) = mysql_write_diagnostic(engine, diagnostics) {
                return Err(error);
            }
            results.push(RowChangeResult {
                index: row.index,
                // `affected_rows` 是驱动真实返回值，原样进 `outcome`：
                // 冲突/未命中时也不能抹成 0（`rows_affected()` 会透传到 proto）。
                outcome: classify_rows_affected(row.expected, affected),
            });
        }
    }
    Ok(PlanExecution {
        results,
        cancelled: false,
    })
}

/// 编译一条变更：(SQL 骨架, 绑定参数, 期望影响行数)。
fn compile(
    qualified: &str,
    columns: &[ColumnMeta],
    primary_key: &PrimaryKey,
    change: &RowChange,
    index: usize,
) -> Result<(String, Vec<MyValue>, u64)> {
    let position = index.saturating_add(1);
    let key = change.key();
    if !key.matches(primary_key) {
        return Err(invalid_change(format!(
            "The primary key value count for change {position} does not match the primary key definition"
        )));
    }
    if key.values.iter().any(Value::is_null) {
        return Err(invalid_change(format!(
            "Change {position} cannot use a NULL primary key value"
        )));
    }

    let mut params: Vec<MyValue> = Vec::new();
    let sql = match change {
        RowChange::Update { key, changes, .. } => {
            if changes.is_empty() {
                return Err(invalid_change(format!(
                    "Update {position} does not change any columns"
                )));
            }
            let mut assignments = Vec::with_capacity(changes.len());
            let mut seen: Vec<&str> = Vec::with_capacity(changes.len());
            for change in changes {
                let column = resolve_column(columns, &change.column).ok_or_else(|| {
                    invalid_change(format!(
                        "Change {position} references a nonexistent column: {}",
                        change.column
                    ))
                })?;
                if seen.iter().any(|name| name.eq_ignore_ascii_case(column)) {
                    return Err(invalid_change(format!(
                        "Change {position} modifies column {column} more than once"
                    )));
                }
                seen.push(column);
                params.push(bind_cell(&change.value)?);
                assignments.push(format!("{} = ?", quote_identifier(column)));
            }
            for value in &key.values {
                params.push(bind_cell(value)?);
            }
            format!(
                "UPDATE {qualified} SET {} WHERE {}",
                assignments.join(", "),
                key_condition(primary_key)
            )
        }
        RowChange::Delete { key, .. } => {
            for value in &key.values {
                params.push(bind_cell(value)?);
            }
            format!(
                "DELETE FROM {qualified} WHERE {}",
                key_condition(primary_key)
            )
        }
    };
    Ok((sql, params, change.effective_expected_rows()))
}

/// `WHERE `pk1` = ? AND `pk2` = ?`：主键列名取自 schema，不是客户端文本。
///
/// MariaDB 的占位符是裸 `?`，参数按 SQL 中出现顺序绑定：
/// `UPDATE` 先绑定 SET 的值，再绑定主键值。
fn key_condition(primary_key: &PrimaryKey) -> String {
    primary_key
        .column_names()
        .iter()
        .map(|name| format!("{} = ?", quote_identifier(name)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// 客户端给的列名 → schema 里的规范列名（大小写以数据库为准）。
///
/// 只有解析成功后才把**规范名**拼进 SQL，客户端提供的标识符文本永远不进 SQL。
pub(crate) fn resolve_column<'a>(columns: &'a [ColumnMeta], requested: &str) -> Option<&'a str> {
    resolve_column_meta(columns, requested).map(|column| column.name.as_str())
}

/// 客户端给的列名 → 完整的列元数据（大小写以数据库为准）。
fn resolve_column_meta<'a>(columns: &'a [ColumnMeta], requested: &str) -> Option<&'a ColumnMeta> {
    columns
        .iter()
        .find(|column| column.name.eq_ignore_ascii_case(requested))
}

fn transaction_failed() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_FAILED,
        "The transaction failed and can only be rolled back",
    )
}

fn transaction_lost() -> Error {
    Error::new(
        ErrorCode::from_static("mariadb.transaction_lost"),
        sqarvo_common::ErrorCategory::Unavailable,
        "The transaction was lost when the connection closed. The commit outcome is unknown. Reconnect to continue",
    )
}

/// 服务端 1792（只读事务拒绝写入）统一映射为 `table_data.read_only`，
/// 让前端不必按驱动分支处理「只读」。
fn map_read_only(error: Error) -> Error {
    if error.code() == crate::error::READ_ONLY_TRANSACTION {
        return read_only_transaction().with_source(error);
    }
    error
}

/// 强类型值 → MariaDB 绑定参数（二进制协议）。
///
/// `Decimal` 以十进制文本绑定（不经 `f64`），`DATETIME(6)`/`TIME(6)` 保留微秒，
/// 二进制与文本各自走 `Bytes`，不拼进 SQL 文本。
fn bind_cell(value: &Value) -> Result<MyValue> {
    let bound = match value {
        Value::Null => MyValue::NULL,
        Value::Bool(value) => MyValue::Int(i64::from(u8::from(*value))),
        Value::Int(value) => MyValue::Int(*value),
        Value::UInt(value) => MyValue::UInt(*value),
        Value::Float(value) => MyValue::Double(*value),
        Value::Decimal(value) => MyValue::Bytes(value.to_string().into_bytes()),
        Value::Text(value) | Value::Json(value) => MyValue::Bytes(value.clone().into_bytes()),
        Value::Bytes(value) => MyValue::Bytes(value.clone()),
        Value::Date(value) => MyValue::Date(
            mysql_year(value.year())?,
            u8::from(value.month()),
            value.day(),
            0,
            0,
            0,
            0,
        ),
        Value::Time(value) => MyValue::Time(
            false,
            0,
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        // MariaDB 把 `TIMESTAMP` 列按会话时区的墙上时间返回；绑定同样用墙上时间。
        Value::DateTime(value) => MyValue::Date(
            mysql_year(value.year())?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        Value::Timestamp(value) => MyValue::Date(
            mysql_year(value.year())?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        Value::Uuid(value) => MyValue::Bytes(value.to_string().into_bytes()),
        Value::Array(_) | Value::Unsupported { .. } => {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                format!(
                    "This MariaDB driver version does not support writing {} values",
                    value.kind_name()
                ),
            ));
        }
    };
    Ok(bound)
}

fn mysql_year(year: i32) -> Result<u16> {
    u16::try_from(year).map_err(|_| {
        Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "The year is outside the MariaDB date range",
        )
    })
}

/// 从一行里取出主键列的值（按主键顺序）。
fn primary_key_values(
    row: &Row,
    columns: &[ColumnMeta],
    primary_key: &PrimaryKey,
) -> Result<Vec<Value>> {
    let mut values = Vec::with_capacity(primary_key.len());
    for name in primary_key.column_names() {
        let index = columns
            .iter()
            .position(|column| column.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::internal("A primary key column is missing from the browse result")
            })?;
        let cell: &Cell = row.get(index).ok_or_else(|| {
            Error::internal("A primary key column is missing from the browse result")
        })?;
        if cell.truncated {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The primary key value exceeds the cell size limit. Reduce the column value size or use a surrogate primary key to generate pagination cursors",
            ));
        }
        values.push(cell.value.clone());
    }
    Ok(values)
}

/// 主键值 → MariaDB 绑定参数。
///
/// 走二进制协议：`DECIMAL` 以十进制文本、`DATETIME(6)` 以年月日时分秒微秒绑定，
/// 不经过浮点，也不拼进 SQL 文本。
fn bind_value(value: &Value) -> Result<MyValue> {
    let bound = match value {
        Value::Null => return Err(Error::internal("Primary key value cannot be NULL")),
        Value::Bool(value) => MyValue::Int(i64::from(u8::from(*value))),
        Value::Int(value) => MyValue::Int(*value),
        Value::UInt(value) => MyValue::UInt(*value),
        Value::Float(value) => MyValue::Double(*value),
        Value::Decimal(value) => MyValue::Bytes(value.to_string().into_bytes()),
        Value::Text(value) | Value::Json(value) => MyValue::Bytes(value.clone().into_bytes()),
        Value::Bytes(value) => MyValue::Bytes(value.clone()),
        Value::Date(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_pk("date"))?,
            u8::from(value.month()),
            value.day(),
            0,
            0,
            0,
            0,
        ),
        Value::Time(value) => MyValue::Time(
            false,
            0,
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        Value::DateTime(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_pk("datetime"))?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        // MariaDB 的 `TIMESTAMP` 列在结果集里按墙上时间映射为 `DateTime`；
        // 若上游确实给了带偏移类型，按墙上时间绑定（与驱动其余路径一致）。
        Value::Timestamp(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_pk("timestamp"))?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        other => return Err(unsupported_pk(other.kind_name())),
    };
    Ok(bound)
}

fn unsupported_pk(kind: &str) -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        format!("This MariaDB driver version does not support pagination with {kind} primary keys"),
    )
}

/// 方言安全的标识符引用：反引号包裹，内部反引号翻倍。
///
/// 只有对象名与列名走这里；任何**值**都不进入 SQL 文本，一律参数绑定。
pub(crate) fn quote_identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

// ---------------------------------------------------------------------------
// 插入新行（v0.2.2，#85）
// ---------------------------------------------------------------------------

/// 单行预校验失败：不发送 SQL，但**仍要**进逐行结果。
#[derive(Debug, Clone)]
struct RowRejection {
    /// 稳定错误码（`table_data.*`）。
    code: ErrorCode,
    /// 可安全展示的说明，不含 SQL 与参数值。
    message: String,
}

impl RowRejection {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn into_result(self, index: usize) -> InsertRowResult {
        InsertRowResult {
            index,
            outcome: InsertOutcome::Failed { code: self.code },
            // 失败行不回传主键：部分回传会让前端用错误的主键去改行。
            key: None,
            message: Some(self.message),
        }
    }
}

/// 一列能否被显式写入（`information_schema.COLUMNS.EXTRA`）。
#[derive(Debug, Clone, Copy, Default)]
struct ColumnFlags {
    /// `auto_increment`：允许显式写值，省略时由数据库生成。
    auto_increment: bool,
    /// `VIRTUAL GENERATED` / `STORED GENERATED`：不允许显式写值。
    generated: bool,
}

/// 编译好的一批插入。
struct InsertPlan {
    /// 与请求行一一对应。
    rows: Vec<CompiledInsert>,
}

/// 单行的编译结果。
enum CompiledInsert {
    Ready(InsertStatement),
    Rejected(RowRejection),
}

/// 插入后主键的来源。
///
/// MariaDB 只在 `AUTO_INCREMENT` 列上给出生成值（`LAST_INSERT_ID()`）；复合主键
/// 里其余列必须由调用方给出，或本身也是自增列（MariaDB 不允许两个自增列，但
/// 这里的表达不依赖该限制）。
enum KeyPlan {
    /// 表没有主键：插入可行，但没有可回传的主键（不编造）。
    None,
    /// 全部主键列都由本行给出。
    Provided(RowKey),
    /// The primary key contains an auto-increment slot settled after insertion.
    AutoIncrement(Vec<KeySlot>),
}

/// 主键位置上的取值来源。
enum KeySlot {
    /// 本行给出的值。
    Given(Value),
    /// An explicit value may still cause MySQL to generate an ID, e.g. zero.
    AutoIncrement {
        unsigned: bool,
        supplied: Option<Value>,
    },
}

/// 单行 INSERT 的 SQL 骨架与绑定参数。
struct InsertStatement {
    /// 只有标识符（已引用/转义）与 `?` 占位符，没有任何值。
    sql: String,
    /// 绑定参数，顺序与占位符严格对应。
    params: Vec<MyValue>,
    /// 插入后主键怎么来。
    key: KeyPlan,
}

impl InsertPlan {
    fn compile(
        qualified: &str,
        columns: &[ColumnMeta],
        primary_key: &PrimaryKey,
        flags: &[(String, ColumnFlags)],
        rows: &[InsertRow],
    ) -> Result<Self> {
        let mut compiled = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            compiled.push(compile_row(
                qualified,
                columns,
                primary_key,
                flags,
                row,
                index,
            )?);
        }
        Ok(Self { rows: compiled })
    }

    /// 逐行执行：约束错误只影响该行，其余行继续；执行期错误整批 `Err`。
    async fn execute(&self, conn: &mut Conn) -> Result<Vec<InsertRowResult>> {
        let engine = Engine::on(conn);
        let mut results = Vec::with_capacity(self.rows.len());
        for (index, row) in self.rows.iter().enumerate() {
            let statement = match row {
                CompiledInsert::Rejected(rejection) => {
                    results.push(rejection.clone().into_result(index));
                    continue;
                }
                CompiledInsert::Ready(statement) => statement,
            };
            let executed = match conn
                .exec_iter(&statement.sql, Params::Positional(statement.params.clone()))
                .await
            {
                Ok(executed) => executed,
                Err(error) => {
                    if let Some(rejection) = classify_insert_error(&error, index) {
                        results.push(rejection.into_result(index));
                        continue;
                    }
                    return Err(map_read_only(map_error(
                        error,
                        "Failed to execute MariaDB insertion",
                    )));
                }
            };
            let affected = executed.affected_rows();
            let insert_id = executed.last_insert_id();
            let diagnostics = executed.warnings();
            drop(executed);
            if let Some(error) = mysql_write_diagnostic(engine, diagnostics) {
                results.push(
                    RowRejection::new(error.code(), error.message().to_owned()).into_result(index),
                );
                continue;
            }
            // INSERT 的影响行数恒为 1；不是 1 说明语句被改写，那不是成功。
            if affected != 1 {
                results.push(
                    RowRejection::new(
                        ErrorCode::INTERNAL,
                        format!("The insert affected {affected} rows. Expected 1"),
                    )
                    .into_result(index),
                );
                continue;
            }
            let key = resolve_key(conn, &statement.key, engine, insert_id).await?;
            results.push(InsertRowResult {
                index,
                outcome: InsertOutcome::Inserted { rows_affected: 1 },
                key,
                message: None,
            });
        }
        Ok(results)
    }
}

/// Read the generated key from the acknowledged MySQL statement. MariaDB
/// keeps its established connection-local `LAST_INSERT_ID()` path.
async fn resolve_key(
    conn: &mut Conn,
    plan: &KeyPlan,
    engine: Engine,
    insert_id: Option<u64>,
) -> Result<Option<RowKey>> {
    match plan {
        KeyPlan::None => Ok(None),
        KeyPlan::Provided(key) => Ok(Some(key.clone())),
        KeyPlan::AutoIncrement(slots) => {
            let mut values = Vec::with_capacity(slots.len());
            for slot in slots {
                let value = match slot {
                    KeySlot::Given(value) => value.clone(),
                    KeySlot::AutoIncrement {
                        supplied: Some(value),
                        ..
                    } if engine == Engine::MariaDb || insert_id.is_none() => value.clone(),
                    KeySlot::AutoIncrement { unsigned, supplied } => {
                        let generated = match engine {
                            Engine::MySql => insert_id,
                            Engine::MariaDb => conn
                                .query_first("SELECT LAST_INSERT_ID()")
                                .await
                                .map_err(|error| {
                                    map_error(error, "Failed to read the auto-increment value")
                                })?,
                        }
                        .ok_or_else(|| {
                            Error::internal("The insert did not acknowledge a generated key")
                        })?;
                        if *unsigned {
                            Value::UInt(generated)
                        } else {
                            let signed = i64::from_ne_bytes(generated.to_ne_bytes());
                            if signed < 0 && supplied.as_ref() != Some(&Value::Int(signed)) {
                                return Err(Error::internal(
                                    "The generated key exceeds the signed column range",
                                ));
                            }
                            Value::Int(signed)
                        }
                    }
                };
                values.push(value);
            }
            Ok(Some(RowKey::new(values)))
        }
    }
}

/// 编译一行：解析列名、做可提前判定的校验、生成 SQL 骨架与参数。
///
/// 返回 `Err` 只用于**请求级**非法（列不存在）：那种问题改请求才能解决，整批
/// 一条 SQL 都不该发。行级问题（生成列、NOT NULL）返回
/// [`CompiledInsert::Rejected`]，由调用方逐行上报。
fn compile_row(
    qualified: &str,
    columns: &[ColumnMeta],
    primary_key: &PrimaryKey,
    flags: &[(String, ColumnFlags)],
    row: &InsertRow,
    index: usize,
) -> Result<CompiledInsert> {
    let position = index.saturating_add(1);
    let mut names: Vec<&str> = Vec::with_capacity(row.values.len());
    let mut params: Vec<MyValue> = Vec::with_capacity(row.values.len());
    let mut given: Vec<(&str, &Value)> = Vec::with_capacity(row.values.len());

    for change in &row.values {
        let requested = change.column.as_str();
        // 生成列在 `information_schema.COLUMNS` 里**是**可见的，因此必须先判断
        // 「由数据库生成」再解析：否则会拼出一条数据库直接拒绝的 INSERT。
        if flags
            .iter()
            .any(|(name, flags)| name.eq_ignore_ascii_case(requested) && flags.generated)
        {
            return Ok(CompiledInsert::Rejected(RowRejection::new(
                ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE,
                format!(
                    "Column {requested} is generated by the database and cannot be inserted explicitly"
                ),
            )));
        }
        let Some(column) = resolve_column_meta(columns, requested) else {
            return Err(invalid_change(format!(
                "Row {position} references a nonexistent column: {requested}"
            )));
        };
        if !column.nullable && matches!(change.value, Value::Null) {
            return Ok(CompiledInsert::Rejected(RowRejection::new(
                ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION,
                format!("Column {} does not allow NULL. Supply a value", column.name),
            )));
        }
        match bind_cell(&change.value) {
            Ok(bound) => params.push(bound),
            Err(error) => {
                return Ok(CompiledInsert::Rejected(RowRejection::new(
                    error.code(),
                    error.message().to_owned(),
                )));
            }
        }
        names.push(column.name.as_str());
        given.push((column.name.as_str(), &change.value));
    }

    // 省略的 NOT NULL 列：只有「数据库确实没有默认值」才拒绝。
    // 自增列与有默认值的列都交给数据库（自增列在 `information_schema` 里
    // `COLUMN_DEFAULT` 为 NULL，不能据此判成「无默认值」）。
    for column in columns {
        if given
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(&column.name))
        {
            continue;
        }
        if column.nullable || !matches!(column.default_value, ColumnDefault::NoDefault) {
            continue;
        }
        // 自增列与生成列都不要求调用方给值：前者由序列生成，后者由表达式算出。
        let flags = flags
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&column.name))
            .map(|(_, flags)| *flags)
            .unwrap_or_default();
        if flags.auto_increment || flags.generated {
            continue;
        }
        return Ok(CompiledInsert::Rejected(RowRejection::new(
            ErrorCode::TABLE_DATA_NOT_NULL_WITHOUT_DEFAULT,
            format!(
                "Column {} requires a value and the database has no default",
                column.name
            ),
        )));
    }

    let sql = if names.is_empty() {
        // 全默认值：空列清单，交给数据库（`INSERT INTO t () VALUES ()`）。
        format!("INSERT INTO {qualified} () VALUES ()")
    } else {
        let placeholders = std::iter::repeat_n("?", params.len())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "INSERT INTO {qualified} ({}) VALUES ({placeholders})",
            names
                .iter()
                .map(|name| quote_identifier(name))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };

    Ok(CompiledInsert::Ready(InsertStatement {
        sql,
        params,
        key: compile_key(primary_key, columns, flags, &given)?,
    }))
}

/// 主键值怎么来：全部给出就原样回传；有自增列被省略就插入后取生成值。
///
/// 省略了**非自增**主键列时整批拒绝（不发 SQL）：那种生成值只有数据库知道，
/// 而驱动无法安全地定位新行（MariaDB 没有 rowid），编一个主键比不回传更糟。
fn compile_key(
    primary_key: &PrimaryKey,
    columns: &[ColumnMeta],
    flags: &[(String, ColumnFlags)],
    given: &[(&str, &Value)],
) -> Result<KeyPlan> {
    if primary_key.is_empty() {
        return Ok(KeyPlan::None);
    }
    let mut slots = Vec::with_capacity(primary_key.len());
    let mut auto_increment_key = false;
    for name in primary_key.column_names() {
        let supplied = given
            .iter()
            .find(|(column, _)| column.eq_ignore_ascii_case(name))
            .map(|(_, value)| (*value).clone());
        let auto_increment = flags
            .iter()
            .any(|(column, flags)| column.eq_ignore_ascii_case(name) && flags.auto_increment);
        if !auto_increment {
            let value = supplied.ok_or_else(|| Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                format!(
                    "Primary key column {name} was omitted and is not auto-incrementing. Supply the column explicitly so the complete inserted primary key can be returned"
                ),
            ))?;
            slots.push(KeySlot::Given(value));
            continue;
        }
        let unsigned = columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(name))
            .is_some_and(|column| {
                matches!(
                    column.column_type,
                    sqarvo_driver_api::ColumnType::Integer { unsigned: true, .. }
                )
            });
        auto_increment_key = true;
        slots.push(KeySlot::AutoIncrement { unsigned, supplied });
    }
    if auto_increment_key {
        Ok(KeyPlan::AutoIncrement(slots))
    } else {
        let values = slots
            .into_iter()
            .filter_map(|slot| match slot {
                KeySlot::Given(value) => Some(value),
                KeySlot::AutoIncrement { .. } => None,
            })
            .collect();
        Ok(KeyPlan::Provided(RowKey::new(values)))
    }
}

/// 读 `information_schema.COLUMNS.EXTRA`：区分自增列与生成列。
///
/// 只有插入路径需要这两项：自增列在 `COLUMN_DEFAULT` 上是 NULL（看起来像「没有
/// 默认值」，但省略它是合法的），生成列则完全不能显式写值。
async fn column_flags(
    conn: &mut Conn,
    database: &str,
    table: &str,
) -> Result<Vec<(String, ColumnFlags)>> {
    let rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT COLUMN_NAME, EXTRA FROM information_schema.COLUMNS \
             WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?",
            (database, table),
        )
        .await
        .map_err(|error| map_error(error, "Failed to read MariaDB column properties"))?;
    let mut flags = Vec::with_capacity(rows.len());
    for row in &rows {
        let name = row
            .get::<String, _>(0)
            .ok_or_else(|| Error::internal("Column attributes are missing COLUMN_NAME"))?;
        let extra = row
            .get::<Option<String>, _>(1)
            .flatten()
            .unwrap_or_default();
        let lower = extra.to_ascii_lowercase();
        flags.push((
            name,
            ColumnFlags {
                auto_increment: lower.contains("auto_increment"),
                // `DEFAULT_GENERATED` 也含 "generated"，但它表示「默认值由表达式生成」，
                // 列本身仍可显式写入，不能误判。
                generated: lower.contains("virtual generated")
                    || lower.contains("stored generated"),
            },
        ));
    }
    Ok(flags)
}

/// 把插入语句的错误分成「该行的问题」与「整批无法继续」。
///
/// 只有约束类错误能逐行上报（返回 `Some`）；权限、死锁、连接丢失、语法错误等一律
/// 返回 `None`，由调用方整批回滚并 `Err`。
fn classify_insert_error(error: &mysql_async::Error, index: usize) -> Option<RowRejection> {
    let mysql_async::Error::Server(server) = error else {
        return None;
    };
    let message = format!("Failed to insert row {}", index.saturating_add(1));
    let rejection =
        |code, detail: &str| Some(RowRejection::new(code, format!("{message}：{detail}")));
    match server.code {
        // ER_DUP_ENTRY / ER_DUP_ENTRY_WITH_KEY_NAME
        1062 | 1586 => rejection(
            ErrorCode::TABLE_DATA_UNIQUE_VIOLATION,
            "The value already exists and violates a primary key or unique constraint",
        ),
        // ER_BAD_NULL_ERROR
        1048 => rejection(
            ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION,
            "A column does not allow NULL",
        ),
        // ER_NO_DEFAULT_FOR_FIELD
        1364 => rejection(
            ErrorCode::TABLE_DATA_NOT_NULL_WITHOUT_DEFAULT,
            "A NOT NULL column has no supplied value or default",
        ),
        // 长度 / 取值越界 / 类型不匹配：ER_DATA_TOO_LONG、ER_WARN_DATA_OUT_OF_RANGE、
        // ER_WARN_DATA_TRUNCATED、ER_TRUNCATED_WRONG_VALUE_FOR_FIELD、
        // ER_TRUNCATED_WRONG_VALUE、ER_DATA_OUT_OF_RANGE
        1406 | 1264 | 1265 | 1366 | 1292 | 1690 => rejection(
            ErrorCode::CONFIG_INVALID,
            "The value exceeds the column type or length limit",
        ),
        // ER_NO_REFERENCED_ROW_2 / ER_ROW_IS_REFERENCED_2 / ER_CHECK_CONSTRAINT_VIOLATED /
        // ER_CONSTRAINT_FAILED
        1452 | 1451 | 3819 | 4025 => rejection(
            ErrorCode::CONFIG_INVALID,
            "The value violates the column definition (foreign key or CHECK constraint)",
        ),
        // ER_NON_DEFAULT_VALUE_FOR_GENERATED_COLUMN：生成列被显式写值
        1906 => rejection(
            ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE,
            "A generated column was written explicitly",
        ),
        _ => None,
    }
}

/// 插入一批新行：整批一个事务（自动提交）或一个 savepoint（事务模式）。
///
/// 语义（ADR 0019，编排者裁定）：
///
/// - **继续执行其余行**：任一行失败不打断后面的行，以便一次报全所有冲突；
/// - **整批原子**：只要有一行失败就整批回滚（自动提交 → `ROLLBACK`；事务模式 →
///   `ROLLBACK TO SAVEPOINT`，外层事务仍可用），`rolled_back = true`、
///   `total_rows_affected = 0`，逐行结果仍全部返回；
/// - **省略 ≠ NULL**：只把给出的列写进 `INSERT` 的列清单，未给出的列交给数据库默认值。
async fn insert(
    conn: &mut Conn,
    transaction: EditTransaction,
    object: &ObjectRef,
    rows: &[InsertRow],
    guard: Option<&QueryWriteGuard>,
) -> Result<InsertReport> {
    let batch = WriteBatch::start(conn, transaction, "sqarvo_row_insert").await?;
    let result = async {
        let target = lock_write_target(conn, object, Some(rows)).await?;
        if let Some(guard) = guard {
            crate::query_edit::verify(conn, &guard.target, &target).await?;
            for row in rows {
                guard.validate_columns(&row.values)?;
            }
        }
        let (columns, primary_key) = write_columns(conn, &target.object).await?;
        let flags = target.column_flags(conn).await?;
        let plan = InsertPlan::compile(&target.qualified, &columns, &primary_key, &flags, rows)?;
        plan.execute(conn).await
    }
    .await;
    match result {
        Ok(results) if has_failures(&results) => {
            batch.rollback(conn).await?;
            Ok(report(results, true))
        }
        Ok(results) => {
            batch.finish(conn).await?;
            Ok(report(results, false))
        }
        Err(error) => Err(batch.abort(conn, error).await),
    }
}

fn has_failures(results: &[InsertRowResult]) -> bool {
    results.iter().any(|result| !result.outcome.is_inserted())
}

fn report(results: Vec<InsertRowResult>, rolled_back: bool) -> InsertReport {
    InsertReport {
        results,
        deferred: 0,
        rolled_back,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_driver_api::{ColumnChange, FilterCondition, PrimaryKeyColumn};

    fn primary_key(names: &[&str]) -> PrimaryKey {
        PrimaryKey::new(
            names
                .iter()
                .enumerate()
                .map(|(index, name)| PrimaryKeyColumn {
                    name: (*name).to_owned(),
                    position: u32::try_from(index).unwrap() + 1,
                })
                .collect(),
        )
    }

    #[test]
    fn identifiers_are_backtick_quoted_and_escaped() {
        assert_eq!(quote_identifier("orders"), "`orders`");
        assert_eq!(quote_identifier("we`ird"), "`we``ird`");
        assert_eq!(quote_identifier("a; DROP TABLE t"), "`a; DROP TABLE t`");
    }

    fn browse_columns() -> Vec<ColumnMeta> {
        vec![
            column("id", false, ColumnDefault::NoDefault),
            column("name", true, ColumnDefault::Null),
            column("score", true, ColumnDefault::Null),
        ]
    }

    fn sort(column: &str, direction: SortDirection) -> SortKey {
        SortKey {
            column: column.to_owned(),
            direction,
        }
    }

    fn condition(column: &str, operator: FilterOperator, value: Option<Value>) -> FilterCondition {
        FilterCondition {
            column: column.to_owned(),
            operator,
            value,
        }
    }

    /// 无请求排序 → 主键升序（v0.2.2 行为）；无主键表不编造 `ORDER BY`。
    #[test]
    fn order_defaults_to_primary_key_ascending() {
        let columns = browse_columns();
        let primary_key = primary_key(&["id"]);
        assert_eq!(
            compile_order(&columns, &primary_key, &[])
                .unwrap()
                .as_deref(),
            Some("`id` ASC")
        );
        assert_eq!(
            compile_order(&columns, &PrimaryKey::default(), &[]).unwrap(),
            None,
            "无主键表没有可声明的顺序"
        );
    }

    /// 多列排序按给出顺序、方向显式；列名取 schema 规范名（客户端大小写不进 SQL）。
    #[test]
    fn order_uses_requested_keys_in_given_order() {
        let columns = browse_columns();
        let keys = vec![
            sort("NAME", SortDirection::Desc),
            sort("id", SortDirection::Asc),
        ];
        assert_eq!(
            compile_order(&columns, &primary_key(&["id"]), &keys)
                .unwrap()
                .as_deref(),
            Some("`name` DESC, `id` ASC")
        );
    }

    #[test]
    fn order_rejects_unknown_column() {
        let columns = browse_columns();
        let keys = vec![sort("nope", SortDirection::Asc)];
        let error = compile_order(&columns, &primary_key(&["id"]), &keys).unwrap_err();
        assert_eq!(error.code(), ErrorCode::CONFIG_INVALID);
        assert!(!error.message().contains("ORDER BY"), "文案不得回显 SQL");
    }

    /// 值只能进参数：把匹配串拼进 SQL 时这条断言立刻失败。
    #[test]
    fn filter_binds_values_and_never_inlines_them() {
        let columns = browse_columns();
        let filter = Filter::new(vec![
            condition(
                "name",
                FilterOperator::Like,
                Some(Value::Text("a%b_c".to_owned())),
            ),
            condition("score", FilterOperator::Ge, Some(Value::Int(10))),
        ]);
        let compiled = compile_filter(&columns, Some(&filter)).unwrap();
        assert_eq!(compiled.terms, vec!["`name` LIKE ?", "`score` >= ?"]);
        assert_eq!(
            compiled.params,
            vec![MyValue::Bytes(b"a%b_c".to_vec()), MyValue::Int(10),]
        );
        for term in &compiled.terms {
            assert!(!term.contains('%'), "LIKE 通配符必须留在参数里：{term}");
            assert!(!term.contains("10"), "值不得进入 SQL 文本：{term}");
        }
    }

    /// `IS NULL` / `IS NOT NULL` 忽略值，也不产生任何绑定参数。
    #[test]
    fn filter_null_operators_bind_nothing() {
        let columns = browse_columns();
        let filter = Filter::new(vec![
            condition("name", FilterOperator::IsNull, None),
            condition("score", FilterOperator::IsNotNull, None),
        ]);
        let compiled = compile_filter(&columns, Some(&filter)).unwrap();
        assert_eq!(
            compiled.terms,
            vec!["`name` IS NULL", "`score` IS NOT NULL"]
        );
        assert_eq!(compiled.params, Vec::<MyValue>::new());
    }

    #[test]
    fn filter_maps_every_comparison_operator() {
        let columns = browse_columns();
        let cases = [
            (FilterOperator::Eq, "`id` = ?"),
            (FilterOperator::Ne, "`id` <> ?"),
            (FilterOperator::Lt, "`id` < ?"),
            (FilterOperator::Le, "`id` <= ?"),
            (FilterOperator::Gt, "`id` > ?"),
            (FilterOperator::Ge, "`id` >= ?"),
        ];
        for (operator, expected) in cases {
            let filter = Filter::new(vec![condition("id", operator, Some(Value::Int(1)))]);
            let compiled = compile_filter(&columns, Some(&filter)).unwrap();
            assert_eq!(compiled.terms, vec![expected.to_owned()]);
            assert_eq!(compiled.params, vec![MyValue::Int(1)]);
        }
    }

    #[test]
    fn filter_rejects_unknown_column_and_missing_value() {
        let columns = browse_columns();
        let unknown = Filter::new(vec![condition(
            "nope",
            FilterOperator::Eq,
            Some(Value::Int(1)),
        )]);
        assert_eq!(
            compile_filter(&columns, Some(&unknown)).unwrap_err().code(),
            ErrorCode::CONFIG_INVALID
        );

        let missing = Filter::new(vec![condition("id", FilterOperator::Eq, None)]);
        assert_eq!(
            compile_filter(&columns, Some(&missing)).unwrap_err().code(),
            ErrorCode::CONFIG_INVALID
        );
    }

    /// 比较算子的值是 SQL NULL：拒绝并指路，不静默变成「永远为假」的空结果集。
    #[test]
    fn filter_rejects_null_value_for_comparison() {
        let columns = browse_columns();
        let filter = Filter::new(vec![condition(
            "name",
            FilterOperator::Eq,
            Some(Value::Null),
        )]);
        let error = compile_filter(&columns, Some(&filter)).unwrap_err();
        assert_eq!(error.code(), ErrorCode::CONFIG_INVALID);
        assert!(error.message().contains("IS NULL"));
    }

    /// 空 `conditions` 等价于不过滤：不产生任何 WHERE 片段。
    #[test]
    fn empty_filter_compiles_to_nothing() {
        let columns = browse_columns();
        assert!(compile_filter(&columns, None).unwrap().is_empty());
        assert!(
            compile_filter(&columns, Some(&Filter::default()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn single_column_key_uses_one_placeholder() {
        let mut params = Vec::new();
        let sql = keyset_condition(&primary_key(&["id"]), &mut params, &[Value::Int(5)]).unwrap();
        assert_eq!(sql, "(`id` > ?)");
        assert_eq!(params, vec![MyValue::Int(5)]);
    }

    #[test]
    fn composite_key_expands_to_lexicographic_terms() {
        let mut params = Vec::new();
        let sql = keyset_condition(
            &primary_key(&["tenant", "id"]),
            &mut params,
            &[Value::Int(1), Value::Int(7)],
        )
        .unwrap();
        assert_eq!(sql, "(`tenant` > ?) OR (`tenant` = ? AND `id` > ?)");
        // 前缀列按占位符顺序重复绑定。
        assert_eq!(
            params,
            vec![MyValue::Int(1), MyValue::Int(1), MyValue::Int(7)]
        );
    }

    #[test]
    fn key_shape_mismatch_is_rejected() {
        let mut params = Vec::new();
        assert!(
            keyset_condition(&primary_key(&["a", "b"]), &mut params, &[Value::Int(1)]).is_err()
        );
    }

    #[test]
    fn datetime_binding_keeps_microseconds_without_float() {
        use time::{Date, Month, PrimitiveDateTime, Time};
        let value = Value::DateTime(PrimitiveDateTime::new(
            Date::from_calendar_date(2026, Month::November, 5).unwrap(),
            Time::from_hms_micro(1, 2, 3, 456_789).unwrap(),
        ));
        assert_eq!(
            bind_value(&value).unwrap(),
            MyValue::Date(2026, 11, 5, 1, 2, 3, 456_789)
        );
    }

    fn column(name: &str, nullable: bool, default: ColumnDefault) -> ColumnMeta {
        ColumnMeta {
            name: name.to_owned(),
            ordinal: 1,
            column_type: sqarvo_driver_api::ColumnType::Text { length: None },
            nullable,
            original_type_name: Some("varchar(32)".to_owned()),
            default_value: default,
            character_set: None,
            collation: None,
        }
    }

    /// 插入语句必须是「骨架 + 占位符」：值只能进参数，省略的列不进列清单。
    ///
    /// 这条用例锁的是参数化的**方式**：把绑定改成字符串拼接时，SQL 里会出现
    /// `DROP TABLE`，断言立刻失败。
    #[test]
    fn insert_sql_binds_values_and_omits_missing_columns() {
        let columns = vec![
            column("id", false, ColumnDefault::NoDefault),
            column("v", true, ColumnDefault::Null),
        ];
        let primary_key = primary_key(&["id"]);
        let flags = vec![
            (
                "id".to_owned(),
                ColumnFlags {
                    auto_increment: true,
                    generated: false,
                },
            ),
            ("v".to_owned(), ColumnFlags::default()),
        ];
        let row = sqarvo_driver_api::InsertRow::new(vec![ColumnChange {
            column: "V".to_owned(),
            value: Value::Text("'; DROP TABLE orders; --".to_owned()),
        }]);
        let CompiledInsert::Ready(statement) =
            compile_row("`shop`.`orders`", &columns, &primary_key, &flags, &row, 0).unwrap()
        else {
            panic!("合法行不应被拒绝");
        };
        assert_eq!(
            statement.sql, "INSERT INTO `shop`.`orders` (`v`) VALUES (?)",
            "只写给出的列（`id` 由自增生成），列名按 schema 规范化"
        );
        assert!(
            !statement.sql.contains("DROP TABLE"),
            "值绝不能进入 SQL 文本：{}",
            statement.sql
        );
        assert_eq!(
            statement.params,
            vec![MyValue::Bytes(b"'; DROP TABLE orders; --".to_vec())]
        );
        // 主键列被省略且是自增列：插入后取 LAST_INSERT_ID()。
        match statement.key {
            KeyPlan::AutoIncrement(slots) => {
                assert!(matches!(slots.as_slice(), [KeySlot::AutoIncrement { .. }]));
            }
            other => panic!("自增主键应走生成值路径：{}", matches!(other, KeyPlan::None)),
        }

        // 一列都不给：空列清单，整行交给数据库默认值。
        let CompiledInsert::Ready(empty) = compile_row(
            "`shop`.`orders`",
            &columns,
            &primary_key,
            &flags,
            &sqarvo_driver_api::InsertRow::new(Vec::new()),
            0,
        )
        .unwrap() else {
            panic!("全默认值行不应被拒绝");
        };
        assert_eq!(empty.sql, "INSERT INTO `shop`.`orders` () VALUES ()");
        assert_eq!(empty.params.len(), 0, "全默认值行不应绑定任何参数");
    }

    /// 省略「非自增且无默认值」的 NOT NULL 列：逐行拒绝，不是整批失败。
    #[test]
    fn omitted_not_null_column_without_default_is_a_row_rejection() {
        let columns = vec![
            column("id", false, ColumnDefault::NoDefault),
            column("v", false, ColumnDefault::NoDefault),
        ];
        let primary_key = primary_key(&["id"]);
        let flags = vec![(
            "id".to_owned(),
            ColumnFlags {
                auto_increment: true,
                generated: false,
            },
        )];
        let row = sqarvo_driver_api::InsertRow::new(Vec::new());
        let CompiledInsert::Rejected(rejection) =
            compile_row("`shop`.`t`", &columns, &primary_key, &flags, &row, 0).unwrap()
        else {
            panic!("缺少必填列应被逐行拒绝");
        };
        assert_eq!(
            rejection.code,
            ErrorCode::TABLE_DATA_NOT_NULL_WITHOUT_DEFAULT
        );
    }

    #[test]
    fn decimal_binds_as_exact_text() {
        let value =
            Value::Decimal(sqarvo_driver_api::Decimal::new("123456".to_owned(), 3).unwrap());
        assert_eq!(
            bind_value(&value).unwrap(),
            MyValue::Bytes(b"123.456".to_vec())
        );
    }
}
