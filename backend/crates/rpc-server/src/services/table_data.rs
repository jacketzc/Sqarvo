//! 表数据域实现（`BrowseTable` / `ApplyRowChanges`，ADR 0017；
//! `InsertRows`，v0.2.2 #85 / ADR 0019）。
//!
//! 本模块只做三件事：Protobuf ↔ 领域类型、调用驱动 `TableDataProvider`、
//! 把领域错误映射为 gRPC 状态。分页语义（双模：键集游标 / offset、排序与筛选下推、
//! 总数三态、无主键只读）由 ADR 0022 定义，具体 SQL 由驱动拼装；服务端**不解析**
//! 游标内容，也不替驱动重排或补行。参数结构（未知枚举、空列名、offset 与游标并用）
//! 在这一层校验并报 `config.invalid`，不让数据库报语法错。
//!
//! # 背压
//!
//! `BrowseTable` 是一元 RPC：一次调用只返回一页，客户端不请求就**不会**产生下一批。
//! 服务端不预取、不缓存下一页，也不在后台推送，因此内存占用上限是「单页行数 ×
//! 单格上限」。页大小由驱动按 `PageRequest::effective_page_size()` 钳制
//! （默认 100、上限 500），越界不报错。
//!
//! # 精确计数的超时（#127）
//!
//! `include_total = true` 时的那次 `COUNT(*)` 有时间上界：`timeout_millis = 0` 用
//! 服务端默认值（2 秒，`DEFAULT_COUNT_TIMEOUT`），其余值原样下传并在 SPI 层钳制到
//! 60 秒上限。超时由驱动自己的中断机制切断这条计数语句（SQLite `sqlite3_interrupt` /
//! MariaDB 控制连接 `KILL QUERY`），本层**照常返回本页数据**：
//! `total_kind = UNKNOWN`、`total_rows = 0`、`total_skipped = true`。
//!
//! 不新增错误码、不报错：计数是可选信息，放弃它不该让「打开表格」失败。`total_skipped`
//! 与「没请求总数」是两件事——前者界面显示「已跳过统计」，后者什么都不显示。
//!
//! 客户端取消在本版**做不到**：`BrowseTable` 是一元 RPC，响应返回前客户端没有可用的
//! 取消通道（`QueryService.Cancel` 只认识 `Execute` 登记的 `query_id`，本 RPC 不带也不
//! 登记 `query_id`）。因此本版给的是「有界超时 + 服务端中断」；是否补一个可取消的计数
//! 入口（`query_id` + 登记表，或流式计数 RPC）见 PR 的待定项与 ADR 0022 §2 修订提案。
//!
//! # 错误分类
//!
//! | 情形 | gRPC 状态 | 稳定错误码 |
//! |---|---|---|
//! | 表/视图不存在 | `NOT_FOUND` | `sqlite.object_not_found` / `mariadb.object_not_found` |
//! | 无权限（MariaDB 在 `information_schema` 不可见） | `NOT_FOUND` | 同上 |
//! | 无主键（浏览） | 浏览成功，`read_only = true` + `READ_ONLY_REASON_NO_PRIMARY_KEY` | — |
//! | 只读连接（浏览） | 浏览成功，`read_only = true` + `READ_ONLY_REASON_CONNECTION_READ_ONLY` | — |
//! | 游标非法/被篡改/不属于该表 | `INVALID_ARGUMENT` | `table_data.cursor_invalid` |
//! | `offset` 与 `page_token` 并用 / 未知排序方向 / 未知筛选算子 | `INVALID_ARGUMENT` | `config.invalid` |
//! | 驱动未实现表数据 | `UNIMPLEMENTED` | `capability.unsupported` |
//! | 空批次 / 主键形状不符 / 值类型错配 | `INVALID_ARGUMENT` | `config.invalid` |
//! | 提交了被截断的值 | `INVALID_ARGUMENT` | `table_data.truncated_value` |
//! | 无主键（编辑）/ 视图 | `FAILED_PRECONDITION` | `table_data.no_primary_key` / `table_data.read_only` |
//! | 只读连接写入 | `FAILED_PRECONDITION` | `table_data.read_only` |
//! | 只读事务写入 | `FAILED_PRECONDITION` | `table_data.read_only` |
//! | 未知/已结束的事务 | `NOT_FOUND` | `transaction.not_found`（绝不退化为自动提交） |
//! | 超过风险阈值未确认 | `FAILED_PRECONDITION` | `table_data.confirmation_required` |
//! | `query_id` 已有在途批次 | `ALREADY_EXISTS` | `query.id_in_use` |
//! | 驱动未实现行变更取消 | `UNIMPLEMENTED` | `capability.unsupported` |
//! | 驱动未声明插入能力 | `UNIMPLEMENTED` | `capability.unsupported` |
//! | 插入空批次 / 值类型未指定 | `INVALID_ARGUMENT` | `config.invalid` |
//! | 插入被截断的值 | `INVALID_ARGUMENT` | `table_data.truncated_value` |
//! | 插入视图 | `FAILED_PRECONDITION` | `table_data.read_only` |
//!
//! # 行编辑的原子性
//!
//! 整批变更由驱动在**一个事务**里执行（无显式事务时驱动自开事务；已有事务时用
//! `SAVEPOINT` 包一层，不替调用方提交）。执行期错误（SQL、约束、连接）整批回滚；
//! 逐行冲突（行已删除、影响行数不符）以 `RowChangeResult` 逐行返回，不打断其余行
//! ——这是 ADR 0017「单行失败不吞掉整批结果」的要求。
//!
//! 批次上限 500 由服务端**钳制**：只执行前 500 条，并在响应里回 `clamped` 与
//! `deferred_changes`，绝不静默丢弃用户编辑。
//!
//! # 插入（v0.2.2，#85）
//!
//! `InsertRows` 与行变更共用风险阈值与会话执行锁，但原子性更强：**整批原子**——任一行
//! 失败会继续跑完其余行（把冲突一次报全），随后整批回滚，`rolled_back = true`、
//! `total_rows_affected = 0`；`inserted_rows` 仍报语句层成功条数。逐行错误走
//! `InsertRowResult.error_code`（`table_data.unique_violation` / `not_null_*` /
//! `column_not_insertable` 等），只有「整批无法执行」才用 `Err`。客户端判成功
//! **必须**看 `rolled_back`，不能只看逐行 outcome。
//!
//! # 会话执行锁（#61、#69）
//!
//! `ApplyRowChanges` 不在本层自己拼「校验事务 → 调驱动」：事务登记校验与驱动写入
//! 由 [`SessionHandle::apply_row_changes`](sqarvo_connection::SessionHandle::apply_row_changes)
//! 收在**同一把**会话执行锁内（ADR 0008）。否则校验通过后、驱动调用前，并发的
//! `Commit` / `Rollback` 可以结束事务，批次会写进已结束的事务或以自动提交落库。
//!
//! `BrowseTable` 与主键查询同样走会话执行锁（#69）：
//! [`SessionHandle::browse`](sqarvo_connection::SessionHandle::browse) /
//! [`SessionHandle::table_primary_key`](sqarvo_connection::SessionHandle::table_primary_key)。
//! 它们读的是**同一条物理连接**——浏览的游标、写批次、DDL 并发时会在连接上交错，
//! 游标可能读到改动中的 schema，错误分类也无法解释。服务端仍只做参数/结果映射，
//! 不为绕过队头阻塞把浏览放回锁外（实测占锁时长见 ADR 0008「现状」一节）。
//!
//! # 取消（#70，ADR 0018）
//!
//! `ApplyRowChanges` 在一元 RPC 期间全程持锁，因此取消**不能**走会话：
//! `CancelRowChanges` 只查 [`RowChangeBatches`] 登记表并把取消令牌置位，全程无
//! `.await`、不 acquire 会话、不取执行锁。批次在下一次行边界看到令牌后整批回滚，
//! 返回 `cancelled = true` 与 `executed_changes`（已执行条数，证明不是取消了已完成批次）。
//!
//! 语义（写在 proto 注释里，与 ADR 0018 一致）：
//!
//! - 取消在**行边界**生效，已开始的那条变更执行完；
//! - 自动提交模式（无 `transaction_id`）整批回滚，库里不留半批；
//! - 事务模式只回滚本批 savepoint，外层事务仍可用；
//! - 取消幂等：重复取消、取消已完成/不存在的批次都返回成功。

use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, SessionId, TransactionId};
use sqarvo_connection::{RowChangeBatches, SessionHandle, SessionManager};
use sqarvo_driver_api::{
    BrowseOptions, ChangeOutcome, ColumnChange, DEFAULT_RISK_CONFIRMATION_ROWS, Filter,
    FilterCondition, FilterOperator, InsertRow, InsertRowsRequest as DomainInsertRowsRequest,
    MAX_ROW_CHANGES_PER_BATCH, MAX_ROWS_PER_INSERT_BATCH, ObjectKind, PageRequest, PrimaryKey,
    QueryWriteGuard, ReadOnlyReason, RowChange, RowChangeCancel, RowChangeRequest, RowKey,
    RowOrder, SortDirection, SortKey, TablePage, TotalKind,
};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::error::to_status;
use crate::proto::common::v1::{ColumnValue as ProtoColumnValue, Empty, ValueKind};
use crate::proto::services::v1::{
    ApplyRowChangesRequest, ApplyRowChangesResponse, BrowseTableRequest, BrowseTableResponse,
    CancelRowChangesRequest, ChangeOutcome as ProtoChangeOutcome, Filter as ProtoFilter,
    FilterOperator as ProtoFilterOperator, InsertOutcome as ProtoInsertOutcome, InsertRowResult,
    InsertRowsRequest, InsertRowsResponse, PrimaryKeyValue, ReadOnlyReason as ProtoReadOnlyReason,
    RowChangeResult, RowDelete, RowKey as ProtoRowKey, RowOrder as ProtoRowOrder, RowUpdate,
    SortDirection as ProtoSortDirection, SortKey as ProtoSortKey, TotalKind as ProtoTotalKind,
    table_data_service_server::TableDataService,
};
use crate::proto::services::v1::{
    CancelTableSnapshotRequest, ReadTableSnapshotRequest, TableSnapshotEvent, TableSnapshotPage,
    table_snapshot_event,
};
use crate::services::mapping;
use crate::services::metadata::object_ref_from_proto;

mod table_action;

/// `TableDataService` 实现。
pub struct TableDataServiceImpl {
    sessions: Arc<SessionManager>,
    snapshots: Arc<Semaphore>,
    snapshot_cancellations: Arc<SnapshotCancellations>,
    /// 在途行变更批次的取消登记表（#70，ADR 0018）。
    ///
    /// 与会话管理器分开：取消路径只能碰这张表，绝不能为了取消去 acquire 会话
    /// （那会取到执行锁，取消就变成「排到批次后面」）。
    batches: Arc<RowChangeBatches>,
}

impl TableDataServiceImpl {
    /// 构造服务。表数据必须绑定到具体会话（不同会话连的是不同的库）。
    ///
    /// 取消登记表由本服务私有创建；断连清理需要共享时用
    /// [`TableDataServiceImpl::with_batches`]。
    #[must_use]
    pub fn new(sessions: Arc<SessionManager>) -> Self {
        Self::with_batches(sessions, Arc::new(RowChangeBatches::with_default_limit()))
    }

    /// 用共享的取消登记表构造（`Services` 装配用：连接域断连时也要能清理）。
    #[must_use]
    pub fn with_batches(sessions: Arc<SessionManager>, batches: Arc<RowChangeBatches>) -> Self {
        Self {
            sessions,
            batches,
            snapshots: Arc::new(Semaphore::new(4)),
            snapshot_cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

type SnapshotCancellations = Mutex<HashMap<QueryId, watch::Sender<bool>>>;

struct SnapshotRegistration {
    id: QueryId,
    cancellations: Arc<SnapshotCancellations>,
}

impl SnapshotRegistration {
    fn start(
        cancellations: &Arc<SnapshotCancellations>,
        id: QueryId,
    ) -> Result<(Self, watch::Receiver<bool>), Status> {
        let (cancel, cancelled) = watch::channel(false);
        let mut entries = cancellations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match entries.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(cancel);
                Ok((
                    Self {
                        id,
                        cancellations: Arc::clone(cancellations),
                    },
                    cancelled,
                ))
            }
            Entry::Occupied(_) => Err(to_status(Error::already_exists(
                ErrorCode::QUERY_ID_IN_USE,
                "A table snapshot with this ID is already running",
            ))),
        }
    }
}

impl Drop for SnapshotRegistration {
    fn drop(&mut self) {
        self.cancellations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

fn row_change_results(
    report: &sqarvo_driver_api::RowChangeReport,
    refreshed: Vec<(usize, sqarvo_driver_api::Row)>,
) -> Vec<RowChangeResult> {
    let mut refreshed = refreshed.into_iter().peekable();
    report
        .results
        .iter()
        .map(|result| {
            let refreshed_browse_row = refreshed
                .next_if(|(index, _)| *index == result.index)
                .and_then(|(_, row)| {
                    // The database has settled the write. Failure to encode
                    // a refreshed row must not replace its confirmed outcome.
                    mapping::rows_to_proto(&[row]).ok()?.pop()
                });
            RowChangeResult {
                change_index: u32::try_from(result.index).unwrap_or(u32::MAX),
                outcome: outcome_to_proto(&result.outcome) as i32,
                rows_affected: result.rows_affected(),
                message: outcome_message(&result.outcome),
                refreshed_browse_row,
            }
        })
        .collect()
}

fn snapshot_terminal(
    snapshot: sqarvo_common::Result<bool>,
    explicit_cancel: bool,
) -> Option<Result<TableSnapshotEvent, Status>> {
    Some(match snapshot {
        Ok(true) => Ok(TableSnapshotEvent {
            event: Some(table_snapshot_event::Event::Completed(Empty {})),
        }),
        Ok(false) if explicit_cancel => Err(to_status(Error::new(
            ErrorCode::QUERY_CANCELLED,
            ErrorCategory::Cancelled,
            "The table snapshot was cancelled and released",
        ))),
        Ok(false) => return None,
        Err(error) => Err(to_status(error)),
    })
}

/// 在途批次的登记守卫：任何返回路径（包括 `?` 提前返回）都会在 Drop 时移除登记，
/// 不会让一个失败的请求把 `query_id` 永久占住。
struct BatchRegistration {
    batches: Arc<RowChangeBatches>,
    id: QueryId,
}

impl Drop for BatchRegistration {
    fn drop(&mut self) {
        self.batches.finish(&self.id);
    }
}

/// 驱动不支持表数据浏览时的统一错误（不返回空页）。
fn table_data_unsupported() -> Status {
    to_status(Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver does not implement table data browsing",
    ))
}

#[tonic::async_trait]
impl TableDataService for TableDataServiceImpl {
    async fn resolve_table_action_impact(
        &self,
        request: Request<crate::proto::services::v1::ResolveTableActionImpactRequest>,
    ) -> Result<Response<crate::proto::services::v1::ResolveTableActionImpactResponse>, Status>
    {
        table_action::resolve_impact(&self.sessions, request.into_inner()).await
    }

    async fn execute_table_action(
        &self,
        request: Request<crate::proto::services::v1::ExecuteTableActionRequest>,
    ) -> Result<Response<Empty>, Status> {
        table_action::execute(&self.sessions, request.into_inner()).await
    }

    type ReadTableSnapshotStream = ReceiverStream<Result<TableSnapshotEvent, Status>>;

    async fn read_table_snapshot(
        &self,
        request: Request<ReadTableSnapshotRequest>,
    ) -> Result<Response<Self::ReadTableSnapshotStream>, Status> {
        let request = request.into_inner();
        let reference = request
            .object
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("ReadTableSnapshot requires object"))?;
        let object = object_ref_from_proto(reference)?;
        if object.qualified_name.catalog.as_deref() != Some(reference.catalog.as_str()) {
            return Err(invalid_browse_argument(
                "A table snapshot requires the native catalog name",
            ));
        }
        let options = BrowseOptions {
            sort: request
                .sort
                .iter()
                .map(sort_key_from_proto)
                .collect::<Result<_, _>>()?,
            filter: filter_from_proto(request.filter.as_ref())?,
            ..BrowseOptions::default()
        };
        let page = PageRequest {
            page_size: request.page_size,
            page_token: None,
        };
        let permit = self
            .snapshots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("Too many table snapshots are running"))?;
        let handle = self
            .sessions
            .acquire(&object.session_id)
            .await
            .map_err(to_status)?;
        let explicit_cancel = !request.snapshot_id.is_empty();
        let (registration, mut cancelled) = SnapshotRegistration::start(
            &self.snapshot_cancellations,
            batch_query_id(&request.snapshot_id)?,
        )?;
        let sessions = Arc::clone(&self.sessions);
        let (send, receive) = mpsc::channel(1);
        tokio::spawn(async move {
            if send.is_closed() {
                return;
            }
            let include_ddl = request.include_ddl;
            let pages = send.clone();
            let snapshot = handle
                .read_table_snapshot(
                    &object,
                    page,
                    options,
                    include_ddl,
                    async {
                        tokio::select! {
                            () = send.closed() => {},
                            _ = cancelled.wait_for(|cancel| *cancel) => {},
                        }
                    },
                    move |page| {
                        let pages = pages.clone();
                        async move {
                            let event = mapping::rows_to_proto(&page.data.rows).map(|rows| {
                                TableSnapshotEvent {
                                    event: Some(table_snapshot_event::Event::Page(
                                        TableSnapshotPage {
                                            columns: mapping::columns_to_proto(&page.data.columns),
                                            rows,
                                            ddl: page.ddl,
                                        },
                                    )),
                                }
                            });
                            let success = event.is_ok();
                            pages.send(event).await.is_ok() && success
                        }
                    },
                )
                .await;
            if snapshot
                .as_ref()
                .is_err_and(|error| error.code() == ErrorCode::TABLE_SNAPSHOT_SESSION_RETIRED)
            {
                let _ = sessions.disconnect(&handle.summary().connection_id).await;
            }
            drop(registration);
            drop(permit);
            if let Some(terminal) = snapshot_terminal(snapshot, explicit_cancel) {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(30), send.send(terminal))
                        .await;
            }
        });
        Ok(Response::new(ReceiverStream::new(receive)))
    }

    async fn cancel_table_snapshot(
        &self,
        request: Request<CancelTableSnapshotRequest>,
    ) -> Result<Response<Empty>, Status> {
        let id = request
            .into_inner()
            .snapshot_id
            .parse()
            .map_err(|_| Status::invalid_argument("Invalid table snapshot ID format"))?;
        if let Some(cancel) = self
            .snapshot_cancellations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
        {
            cancel.send_replace(true);
        }
        Ok(Response::new(Empty {}))
    }

    async fn browse_table(
        &self,
        request: Request<BrowseTableRequest>,
    ) -> Result<Response<BrowseTableResponse>, Status> {
        let request = request.into_inner();
        let object = request
            .object
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("BrowseTable requires object"))?;
        let object = object_ref_from_proto(object)?;

        // offset / 排序 / 筛选 / 总数（ADR 0022）：结构校验在发 SQL 之前完成，
        // 未知枚举值、空列名、offset 与游标并用都在这里变成 `config.invalid`。
        // 先于 `PageRequest` 构造调用：后者会移走 `page_token`。
        let options = browse_options_from_proto(&request)?;

        // 页大小与游标原样交给驱动：0 表示默认值，超出上限由驱动钳制。
        // 服务端不在这里截断或改写游标，否则两处规则会漂移。
        let page = PageRequest {
            page_size: request.page_size,
            page_token: (!request.page_token.is_empty()).then_some(request.page_token),
        };

        let handle = self
            .sessions
            .acquire(&object.session_id)
            .await
            .map_err(to_status)?;
        // 浏览在会话执行锁内执行（#69）：与写入共用同一条连接，语句不得交错。
        let (page, proof) = handle
            .browse_with_edit_proof(&object, &page, &options)
            .await
            .map_err(to_status)?;

        // 总行数在移动 `next_page_token` 之前算好：两者都借用 `page`。
        let total_rows = total_rows_to_proto(&page);

        Ok(Response::new(BrowseTableResponse {
            browse_edit_proof: proof.map_or_else(String::new, |proof| proof.to_string()),
            columns: mapping::columns_to_proto(&page.columns),
            rows: mapping::rows_to_proto(&page.rows)?,
            next_page_token: page.next_page_token.unwrap_or_default(),
            has_more: page.has_more,
            read_only: page.read_only,
            read_only_reason: read_only_reason_to_proto(page.read_only_reason) as i32,
            ordering: ordering_to_proto(page.ordering) as i32,
            total_rows,
            total_kind: total_kind_to_proto(page.total_kind) as i32,
            // 「请求了但没统计完」（#127）与「没请求」必须可区分：前者界面显示
            // 「已跳过统计」，后者什么都不显示。
            total_skipped: page.total_skipped,
        }))
    }

    async fn apply_row_changes(
        &self,
        request: Request<ApplyRowChangesRequest>,
    ) -> Result<Response<ApplyRowChangesResponse>, Status> {
        let request = request.into_inner();
        let object_proto = request
            .object
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("ApplyRowChanges requires object"))?;
        let object = object_ref_from_proto(object_proto)?;
        validate_session_id(&request.session_id, &object.session_id)?;

        // 空批次不是「成功的空操作」：没有变更就没有可提交的内容，按参数错误拒绝。
        if request.updates.is_empty() && request.deletes.is_empty() {
            return Err(to_status(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Row changes must not be empty. Provide at least one entry in updates or deletes",
            )));
        }
        if object.kind != ObjectKind::Table {
            // 视图/物化视图没有可写基底：明确只读，不尝试写入。
            return Err(to_status(Error::failed_precondition(
                ErrorCode::TABLE_DATA_READ_ONLY,
                "The object is read-only and cannot accept row changes",
            )));
        }

        let handle = self
            .sessions
            .acquire(&object.session_id)
            .await
            .map_err(to_status)?;
        let provider = handle.table_data().ok_or_else(table_data_unsupported)?;
        if !provider.supports_row_edits() {
            return Err(to_status(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row editing",
            )));
        }

        // 取消登记（#70）：令牌在**任何驱动语句之前**就登记好，取消请求不会落进
        // 「还没登记」的窗口——早到的取消会让批次在第一条变更前就停下并整批回滚，
        // 而不是被静默丢掉。驱动未实现取消时登记 `None`：`CancelRowChanges` 会明确报
        // capability.unsupported。
        let query_id = batch_query_id(&request.query_id)?;
        let cancellable = provider.supports_row_change_cancellation();
        let cancel = RowChangeCancel::new();
        self.batches
            .register(
                query_id,
                object.session_id,
                cancellable.then(|| cancel.clone()),
            )
            .map_err(to_status)?;
        let _registration = BatchRegistration {
            batches: Arc::clone(&self.batches),
            id: query_id,
        };

        // 主键定义是行定位的唯一依据：列名与顺序都按它校验，绝不按客户端顺序猜。
        // 主键查询也走会话执行锁（#69）：它是同一条连接上的元数据语句，
        // 不能与浏览、执行或另一条写批次交错。仍走表数据能力，能力前提不变。
        let requested_transaction = requested_transaction(&request.transaction_id)?;
        let source = source_query(&request.source_query_id)?;
        let query_guard = match source {
            Some(id) => Some(query_change_guard(
                &handle,
                &request,
                &object,
                &id,
                requested_transaction.as_ref(),
            )?),
            None => None,
        };
        let primary_key = match &query_guard {
            Some(guard) => guard.target.primary_key.clone(),
            None => handle.table_primary_key(&object).await.map_err(to_status)?,
        };
        require_primary_key(&primary_key)?;
        // 批次上限：只把前 500 条转成领域变更，超出部分只计数——不为不会执行的
        // 变更分配对象（AGENTS.md §10：不无界分配），同时把钳制显式回报。
        let total_changes = request.updates.len() + request.deletes.len();
        let deferred_changes = total_changes.saturating_sub(MAX_ROW_CHANGES_PER_BATCH);
        let changes = row_changes_from_proto(&request, &primary_key)?;

        // 风险阈值：每条变更定位一行，因此「预计影响行数」= 本批实际执行的变更数。
        ensure_risk_acknowledged(changes.len(), request.acknowledge_risk)?;

        let (report, renewed_proof, refreshed) = handle
            .apply_row_changes_from_query(
                requested_transaction.as_ref(),
                RowChangeRequest {
                    object: object.clone(),
                    changes,
                    query_guard,
                },
                &cancel,
                source.as_ref(),
                source_query(&request.browse_edit_proof)?.as_ref(),
            )
            .await
            .map_err(to_status)?;

        // 逐行结果原样透传：`rows_affected` 是驱动实际影响的行数（冲突时可能 > 1，
        // 未命中时为 0），成败判定只看 outcome，不在映射层二次加工。
        //
        // 被取消时驱动一定回 `results = []`：已执行的行都回滚了，把它们报成「已应用」
        // 会让界面显示「改了 N 行」而库里一行没动（ADR 0018）。
        let results = row_change_results(&report, refreshed);

        Ok(Response::new(ApplyRowChangesResponse {
            results,
            total_rows_affected: report.rows_affected(),
            clamped: deferred_changes > 0 || report.deferred > 0,
            deferred_changes: u32::try_from(deferred_changes + report.deferred).unwrap_or(u32::MAX),
            cancelled: report.cancelled,
            executed_changes: u32::try_from(report.executed_changes).unwrap_or(u32::MAX),
            query_id: query_id.to_string(),
            browse_edit_proof: renewed_proof.map_or_else(String::new, |proof| proof.to_string()),
        }))
    }

    /// 取消一个在途的行变更批次（#70，ADR 0018）。
    ///
    /// # 为什么这里**不**取会话执行锁
    ///
    /// `ApplyRowChanges` 整批期间都持着会话执行锁（ADR 0008）。取消如果走到
    /// `SessionManager::acquire` + 会话执行锁，就会排在批次后面等它跑完——
    /// 用户点了「取消」却要等整批 500 行结束——这正是本 Issue 要消除的行为，
    /// 而且批次内部的取消等待同一把锁会直接死锁。
    ///
    /// 因此本方法只做三件事：解析 ID、查登记表、原子置位令牌。全程**没有 `.await`**，
    /// 结构上不可能拿到任何异步锁。批次在下一次行边界读到令牌后整批回滚并返回
    /// `cancelled = true`。
    ///
    /// # 幂等
    ///
    /// - 重复取消：令牌已置位，返回成功（`AlreadyCancelled`）；
    /// - 批次未开始 / 已结束 / ID 不存在：返回成功（与 `QueryService.Cancel` 一致）；
    /// - 驱动未实现取消：`capability.unsupported`，绝不假装成功。
    async fn cancel_row_changes(
        &self,
        request: Request<CancelRowChangesRequest>,
    ) -> Result<Response<Empty>, Status> {
        let raw = request.into_inner().query_id;
        let query_id: QueryId = raw
            .trim()
            .parse()
            .map_err(|_| Status::invalid_argument("Invalid query ID format"))?;

        match self.batches.cancel(&query_id) {
            Ok(_outcome) => Ok(Response::new(Empty {})),
            // 幂等：没有在途批次就没有可取消的东西（已完成 / 尚未开始 / 已断开）。
            Err(error) if error.code() == ErrorCode::QUERY_NOT_FOUND => Ok(Response::new(Empty {})),
            Err(error) => Err(to_status(error)),
        }
    }

    /// 插入一批新行（v0.2.2，#85，ADR 0019）。
    ///
    /// # 顺序
    ///
    /// 1. 解析参数、校验会话与对象种类（视图不可插入）；
    /// 2. 确认驱动**声明**了插入能力（未声明 → `capability.unsupported`，绝不返回
    ///    「插入 0 行」冒充成功）；
    /// 3. 钳制到 `MAX_ROWS_PER_INSERT_BATCH`（500），超限部分只计数；
    /// 4. 风险阈值：预计影响行数 = 本批实际执行的行数（插入恒 1 行/行），
    ///    沿用 `DEFAULT_RISK_CONFIRMATION_ROWS`，超阈值未确认直接拒绝，一行都不执行；
    /// 5. 在会话执行锁内完成「事务登记校验 + 驱动插入 + 事务失败态观察」。
    ///
    /// # 原子性
    ///
    /// 驱动在每个事务/保存点内执行整批：任一行失败仍继续跑完其余行（一次报全），
    /// 然后整批回滚并置 `rolled_back = true`。**客户端判成功必须看 `rolled_back`**，
    /// 不能只看逐行 outcome——回滚时逐行结果仍是 `INSERTED`，但行已经不存在。
    async fn insert_rows(
        &self,
        request: Request<InsertRowsRequest>,
    ) -> Result<Response<InsertRowsResponse>, Status> {
        let request = request.into_inner();
        let object_proto = request
            .object
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("InsertRows requires object"))?;
        let object = object_ref_from_proto(object_proto)?;
        validate_session_id(&request.session_id, &object.session_id)?;

        // 空批次不是「插入 0 行」：没有行就没有可提交的内容，按参数错误拒绝。
        if request.rows.is_empty() {
            return Err(to_status(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "The insert batch must not be empty. Provide at least one row in rows",
            )));
        }
        if object.kind != ObjectKind::Table {
            // 视图没有可写基底：明确只读，不尝试写入。
            return Err(to_status(Error::failed_precondition(
                ErrorCode::TABLE_DATA_READ_ONLY,
                "The object is read-only and cannot accept new rows",
            )));
        }

        let handle = self
            .sessions
            .acquire(&object.session_id)
            .await
            .map_err(to_status)?;
        let provider = handle.table_data().ok_or_else(table_data_unsupported)?;
        if !provider.supports_row_insertion() {
            return Err(to_status(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The driver does not implement row insertion, which requires parameterized INSERT and a complete returned primary key",
            )));
        }

        // 批次上限：只为会执行的行分配对象，超出部分只计数（AGENTS.md §10）。
        let deferred_rows = request.rows.len().saturating_sub(MAX_ROWS_PER_INSERT_BATCH);
        let rows = insert_rows_from_proto(&request.rows)?;

        // 风险阈值与行变更共用同一个值，不另立插入专用阈值。
        ensure_risk_acknowledged(rows.len(), request.acknowledge_risk)?;

        let requested_transaction = requested_transaction(&request.transaction_id)?;

        // 主键定义只用于给回传的主键值**命名**（顺序即主键顺序）。读取与插入分别在
        // 执行锁内各走一次，中间没有写路径能改变主键定义。
        let source = source_query(&request.source_query_id)?;
        let query_guard = source
            .map(|id| {
                let target = handle
                    .query_edit_target(&id, &object, requested_transaction.as_ref())
                    .map_err(to_status)?;
                let guard = QueryWriteGuard {
                    target,
                    originals: Vec::new(),
                };
                for row in &rows {
                    guard.validate_columns(&row.values).map_err(to_status)?;
                }
                Ok::<_, Status>(guard)
            })
            .transpose()?;
        let primary_key = match &query_guard {
            Some(guard) => guard.target.primary_key.clone(),
            None => handle.table_primary_key(&object).await.map_err(to_status)?,
        };

        let report = handle
            .insert_rows_from_query(
                requested_transaction.as_ref(),
                DomainInsertRowsRequest {
                    object: object.clone(),
                    rows,
                    query_guard,
                },
                source.as_ref(),
                source_query(&request.browse_edit_proof)?.as_ref(),
            )
            .await
            .map_err(to_status)?;

        let results = report
            .results
            .iter()
            .map(|result| insert_result_to_proto(result, &primary_key))
            .collect::<Result<Vec<_>, Status>>()?;

        Ok(Response::new(InsertRowsResponse {
            results,
            total_rows_affected: report.rows_affected(),
            clamped: deferred_rows > 0 || report.deferred > 0,
            deferred_rows: u32::try_from(deferred_rows + report.deferred).unwrap_or(u32::MAX),
            rolled_back: report.rolled_back,
            inserted_rows: report.inserted_rows(),
        }))
    }
}

/// 一条驱动插入结果 → proto `InsertRowResult`。
///
/// 主键列名取自 `GetPrimaryKey`（驱动只回传值，顺序与主键一致）；失败行不带主键，
/// 避免前端拿半截主键去改行。
fn insert_result_to_proto(
    result: &sqarvo_driver_api::InsertRowResult,
    primary_key: &PrimaryKey,
) -> Result<InsertRowResult, Status> {
    let key = match &result.key {
        Some(key) => Some(ProtoRowKey {
            values: key
                .values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    Ok(PrimaryKeyValue {
                        column: primary_key
                            .columns
                            .get(index)
                            .map(|column| column.name.clone())
                            .unwrap_or_default(),
                        value: Some(mapping::value_to_proto(value)?),
                    })
                })
                .collect::<Result<Vec<_>, Status>>()?,
        }),
        None => None,
    };
    Ok(InsertRowResult {
        row_index: u32::try_from(result.index).unwrap_or(u32::MAX),
        outcome: insert_outcome_to_proto(&result.outcome) as i32,
        key,
        rows_affected: result.rows_affected(),
        error_code: result
            .outcome
            .error_code()
            .map(|code| code.to_string())
            .unwrap_or_default(),
        message: result.message.clone().unwrap_or_default(),
    })
}

/// Protobuf 的插入行 → 驱动插入行（只转换会执行的前 500 行）。
///
/// `VALUE_KIND_UNSPECIFIED` 是非法请求（`config.invalid`）：把「没说类型」当成 NULL
/// 或默认值都会写入错误数据。被截断的值由 `value_from_proto` 拒绝
/// （`table_data.truncated_value`）。
fn insert_rows_from_proto(
    rows: &[crate::proto::services::v1::InsertRow],
) -> Result<Vec<InsertRow>, Status> {
    let mut converted = Vec::with_capacity(rows.len().min(MAX_ROWS_PER_INSERT_BATCH));
    for row in rows.iter().take(MAX_ROWS_PER_INSERT_BATCH) {
        let mut values = Vec::with_capacity(row.values.len());
        for change in &row.values {
            let cell: &ProtoColumnValue = change.value.as_ref().ok_or_else(|| {
                to_status(Error::invalid_argument(
                    ErrorCode::CONFIG_INVALID,
                    format!(
                        "Column {} has no value. Each inserted column requires a ColumnValue",
                        change.column
                    ),
                ))
            })?;
            if cell.kind == ValueKind::Unspecified as i32 {
                return Err(to_status(Error::invalid_argument(
                    ErrorCode::CONFIG_INVALID,
                    format!(
                        "The value for column {} has no type (VALUE_KIND_UNSPECIFIED). Use VALUE_KIND_NULL explicitly to write NULL",
                        change.column
                    ),
                )));
            }
            values.push(ColumnChange {
                column: change.column.clone(),
                value: mapping::value_from_proto(cell)?,
            });
        }
        converted.push(InsertRow::new(values));
    }
    Ok(converted)
}

/// 驱动插入结果 → proto `InsertOutcome`。
fn insert_outcome_to_proto(outcome: &sqarvo_driver_api::InsertOutcome) -> ProtoInsertOutcome {
    match outcome {
        sqarvo_driver_api::InsertOutcome::Inserted { .. } => ProtoInsertOutcome::Inserted,
        sqarvo_driver_api::InsertOutcome::Failed { .. } => ProtoInsertOutcome::Failed,
    }
}

/// 解析请求里的批次 ID；留空时生成一个（该批次随后无法被取消，见 proto 注释）。
fn batch_query_id(raw: &str) -> Result<QueryId, Status> {
    if raw.trim().is_empty() {
        return Ok(QueryId::new());
    }
    raw.trim()
        .parse()
        .map_err(|_| Status::invalid_argument("Invalid query ID format"))
}

/// 风险阈值：预计影响行数超过服务端阈值且未显式确认时拒绝。
fn ensure_risk_acknowledged(proposed_changes: usize, acknowledged: bool) -> Result<(), Status> {
    let proposed = u64::try_from(proposed_changes).unwrap_or(u64::MAX);
    if proposed > DEFAULT_RISK_CONFIRMATION_ROWS && !acknowledged {
        return Err(to_status(Error::failed_precondition(
            ErrorCode::TABLE_DATA_CONFIRMATION_REQUIRED,
            format!(
                "This batch is expected to affect {proposed} rows, exceeding the confirmation threshold of {DEFAULT_RISK_CONFIRMATION_ROWS}. Confirm the operation and retry with acknowledge_risk"
            ),
        )));
    }
    Ok(())
}

/// `session_id` 与 `object.session_id` 必须一致；请求里留空时以 object 为准。
fn validate_session_id(raw: &str, expected: &SessionId) -> Result<(), Status> {
    if raw.trim().is_empty() {
        return Ok(());
    }
    let declared: SessionId = raw
        .parse()
        .map_err(|_| Status::invalid_argument("Invalid session ID format"))?;
    if declared != *expected {
        return Err(Status::invalid_argument(
            "session_id does not match object.session_id",
        ));
    }
    Ok(())
}

/// 解析可选的事务 ID；格式非法时拒绝，绝不忽略。
fn requested_transaction(raw: &str) -> Result<Option<TransactionId>, Status> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    raw.parse()
        .map(Some)
        .map_err(|_| Status::invalid_argument("Invalid transaction ID format"))
}

fn source_query(raw: &str) -> Result<Option<QueryId>, Status> {
    if raw.is_empty() {
        Ok(None)
    } else {
        raw.parse()
            .map(Some)
            .map_err(|_| Status::invalid_argument("Invalid source query ID format"))
    }
}

fn require_primary_key(primary_key: &PrimaryKey) -> Result<(), Status> {
    if primary_key.is_empty() {
        return Err(to_status(Error::failed_precondition(
            ErrorCode::TABLE_DATA_NO_PRIMARY_KEY,
            "The table has no primary key to identify rows reliably for editing",
        )));
    }
    Ok(())
}

fn query_change_guard(
    handle: &SessionHandle,
    request: &ApplyRowChangesRequest,
    object: &sqarvo_driver_api::ObjectRef,
    id: &QueryId,
    transaction: Option<&TransactionId>,
) -> Result<QueryWriteGuard, Status> {
    let target = handle
        .query_edit_target(id, object, transaction)
        .map_err(to_status)?;
    let originals = request
        .updates
        .iter()
        .map(|row| row.original_values.as_slice())
        .chain(
            request
                .deletes
                .iter()
                .map(|row| row.original_values.as_slice()),
        )
        .take(MAX_ROW_CHANGES_PER_BATCH)
        .enumerate()
        .map(|(i, values)| column_changes_from_proto(values, i))
        .collect::<Result<_, _>>()?;
    Ok(QueryWriteGuard { target, originals })
}

/// Protobuf 的 updates + deletes → 驱动变更列表（顺序即 `change_index`）。
///
/// 主键值必须**按主键定义顺序**给全，列名与顺序都要校验：错位会把变更写到别的行。
/// 只转换前 [`MAX_ROW_CHANGES_PER_BATCH`] 条：超出部分不会执行，由调用方续传。
fn row_changes_from_proto(
    request: &ApplyRowChangesRequest,
    primary_key: &PrimaryKey,
) -> Result<Vec<RowChange>, Status> {
    let mut changes = Vec::with_capacity(
        request
            .updates
            .len()
            .saturating_add(request.deletes.len())
            .min(MAX_ROW_CHANGES_PER_BATCH),
    );
    for (index, update) in request
        .updates
        .iter()
        .take(MAX_ROW_CHANGES_PER_BATCH)
        .enumerate()
    {
        changes.push(RowChange::Update {
            key: row_key_from_proto(update, primary_key, index)?,
            changes: column_changes_from_proto(&update.changes, index)?,
            expected_rows_affected: update.expected_rows_affected,
        });
    }
    // 删除排在下标之后，且总数不超过上限：先占满 updates 的名额。
    let remaining = MAX_ROW_CHANGES_PER_BATCH.saturating_sub(changes.len());
    for (offset, delete) in request.deletes.iter().take(remaining).enumerate() {
        changes.push(RowChange::Delete {
            key: row_key_from_proto(delete, primary_key, request.updates.len() + offset)?,
            expected_rows_affected: delete.expected_rows_affected,
        });
    }
    Ok(changes)
}

fn row_key_from_proto(
    change: impl KeyCarrier,
    primary_key: &PrimaryKey,
    index: usize,
) -> Result<RowKey, Status> {
    let position = index.saturating_add(1);
    let Some(key) = change.key() else {
        return Err(Status::invalid_argument(format!(
            "Change {position} is missing a primary key value"
        )));
    };
    if key.values.len() != primary_key.len() {
        return Err(Status::invalid_argument(format!(
            "Change {position} requires a complete primary key ({} columns)",
            primary_key.len()
        )));
    }
    let mut values = Vec::with_capacity(key.values.len());
    for (entry, expected) in key.values.iter().zip(primary_key.columns.iter()) {
        if !entry.column.eq_ignore_ascii_case(&expected.name) {
            return Err(Status::invalid_argument(format!(
                "The primary key column order for change {position} does not match the primary key definition: expected {}, received {}",
                expected.name, entry.column
            )));
        }
        let raw = entry.value.as_ref().ok_or_else(|| {
            Status::invalid_argument(format!(
                "Change {position} is missing a value for primary key column {}",
                expected.name
            ))
        })?;
        let value = mapping::value_from_proto(raw)?;
        if value.is_null() {
            // 主键不允许 NULL：NULL 参与比较会得到 NULL，定位必然落空。
            return Err(Status::invalid_argument(format!(
                "Change {position} cannot use a NULL primary key value"
            )));
        }
        values.push(value);
    }
    Ok(RowKey::new(values))
}

fn column_changes_from_proto(
    changes: &[crate::proto::services::v1::ColumnChange],
    index: usize,
) -> Result<Vec<ColumnChange>, Status> {
    let position = index.saturating_add(1);
    if changes.is_empty() {
        // 空列变更既不能表达「改成什么」，也不能当成删除；按参数错误拒绝。
        return Err(Status::invalid_argument(format!(
            "Update {position} does not change any columns"
        )));
    }
    changes
        .iter()
        .map(|change| {
            if change.column.is_empty() {
                return Err(Status::invalid_argument(format!(
                    "The column name for change {position} must not be empty"
                )));
            }
            let value = change.value.as_ref().ok_or_else(|| {
                Status::invalid_argument(format!(
                    "Change {position} is missing a value for column {}. Use VALUE_KIND_NULL explicitly for NULL",
                    change.column
                ))
            })?;
            Ok(ColumnChange {
                column: change.column.clone(),
                value: mapping::value_from_proto(value)?,
            })
        })
        .collect()
}

/// `RowUpdate` 与 `RowDelete` 都带 `RowKey`；用一个最小 trait 避免重复解构。
trait KeyCarrier {
    fn key(&self) -> Option<&crate::proto::services::v1::RowKey>;
}

impl KeyCarrier for RowUpdate {
    fn key(&self) -> Option<&crate::proto::services::v1::RowKey> {
        self.key.as_ref()
    }
}

impl KeyCarrier for RowDelete {
    fn key(&self) -> Option<&crate::proto::services::v1::RowKey> {
        self.key.as_ref()
    }
}

impl<T: KeyCarrier + ?Sized> KeyCarrier for &T {
    fn key(&self) -> Option<&crate::proto::services::v1::RowKey> {
        (**self).key()
    }
}

fn outcome_to_proto(outcome: &ChangeOutcome) -> ProtoChangeOutcome {
    match outcome {
        ChangeOutcome::Applied { .. } => ProtoChangeOutcome::Applied,
        ChangeOutcome::RowNotFound => ProtoChangeOutcome::RowNotFound,
        ChangeOutcome::Conflict { .. } => ProtoChangeOutcome::Conflict,
    }
}

/// 可安全展示的原因说明：不含 SQL、参数值或凭据。
fn outcome_message(outcome: &ChangeOutcome) -> String {
    match outcome {
        ChangeOutcome::Applied { .. } => String::new(),
        ChangeOutcome::RowNotFound => "The row no longer exists. Another session may have deleted it or changed its primary key".to_owned(),
        ChangeOutcome::Conflict { expected, actual } => {
            format!("The operation affected {actual} rows but expected {expected}. Refresh and retry")
        }
    }
}

fn read_only_reason_to_proto(reason: Option<ReadOnlyReason>) -> ProtoReadOnlyReason {
    match reason {
        None => ProtoReadOnlyReason::Unspecified,
        Some(ReadOnlyReason::NoPrimaryKey) => ProtoReadOnlyReason::NoPrimaryKey,
        Some(ReadOnlyReason::DriverUnsupported) => ProtoReadOnlyReason::DriverUnsupported,
        Some(ReadOnlyReason::ConnectionReadOnly) => ProtoReadOnlyReason::ConnectionReadOnly,
    }
}

/// 浏览请求的 v0.2.3 增量 → SPI 的 [`BrowseOptions`]（ADR 0022）。
///
/// 结构校验全部在这里完成，且**在发 SQL 之前**：未知枚举值、空列名、缺少比较值、
/// `offset` 与 `page_token` 并用都变成 `config.invalid`（`INVALID_ARGUMENT`），不让数据库
/// 报语法错。列名是否真实存在由驱动按 `GetColumns` 白名单校验（需要连接）。
///
/// 这里的校验只读取字段、不拼接 SQL，也不回显任何比较值。
fn browse_options_from_proto(request: &BrowseTableRequest) -> Result<BrowseOptions, Status> {
    // proto3 无法区分「显式 0」与「未设置」：offset = 0 等同未设置（第一行），
    // 因此索引 0 与 page_token 并用不报错，只有 offset > 0 才与游标互斥。
    let offset = (request.offset > 0).then_some(request.offset);
    if offset.is_some() && !request.page_token.is_empty() {
        return Err(to_status(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Specify either offset to jump to a page or page_token to continue pagination",
        )));
    }

    let mut sort = Vec::with_capacity(request.sort.len());
    for key in &request.sort {
        sort.push(sort_key_from_proto(key)?);
    }

    Ok(BrowseOptions {
        offset,
        sort,
        filter: filter_from_proto(request.filter.as_ref())?,
        include_total: request.include_total,
        // 0 = 服务端默认值（驱动侧常量），其余原样交给驱动；上限钳制也在 SPI 层
        // （`effective_total_timeout`），这一层只做「0 ↔ 未设置」的翻译。
        total_timeout: count_timeout_from_millis(request.timeout_millis),
    })
}

/// `timeout_millis = 0` 表示「用服务端默认值」，与 `ExecuteQueryRequest.timeout_millis`
/// 同一口径（proto3 无法区分「显式 0」与「未设置」）。
///
/// 不在这里报错或钳制：超时是保护，不是参数错误；上限由
/// [`BrowseOptions::effective_total_timeout`] 统一处理，避免两处规则漂移。
fn count_timeout_from_millis(millis: u32) -> Option<std::time::Duration> {
    (millis > 0).then(|| std::time::Duration::from_millis(u64::from(millis)))
}

fn sort_key_from_proto(key: &ProtoSortKey) -> Result<SortKey, Status> {
    if key.column.is_empty() {
        return Err(invalid_browse_argument(
            "The sort column name must not be empty",
        ));
    }
    let direction = ProtoSortDirection::try_from(key.direction)
        .map_err(|_| invalid_browse_argument("The sort direction is an unknown enum value"))?;
    let direction = match direction {
        ProtoSortDirection::Asc => SortDirection::Asc,
        ProtoSortDirection::Desc => SortDirection::Desc,
        // 不猜默认方向：猜成升序会让用户以为排序生效了，实际不是他要的方向。
        ProtoSortDirection::Unspecified => {
            return Err(invalid_browse_argument(
                "The sort direction is unspecified. Set SORT_DIRECTION_ASC or SORT_DIRECTION_DESC explicitly",
            ));
        }
    };
    Ok(SortKey {
        column: key.column.clone(),
        direction,
    })
}

/// 空 `conditions` 等价于不过滤（返回 `None`），与老客户端完全不填 `filter` 一致。
fn filter_from_proto(filter: Option<&ProtoFilter>) -> Result<Option<Filter>, Status> {
    let Some(filter) = filter else {
        return Ok(None);
    };
    if filter.conditions.is_empty() {
        return Ok(None);
    }
    let mut conditions = Vec::with_capacity(filter.conditions.len());
    for condition in &filter.conditions {
        conditions.push(filter_condition_from_proto(condition)?);
    }
    Ok(Some(Filter::new(conditions)))
}

fn filter_condition_from_proto(
    condition: &crate::proto::services::v1::filter::Condition,
) -> Result<FilterCondition, Status> {
    if condition.column.is_empty() {
        return Err(invalid_browse_argument(
            "The filter column name must not be empty",
        ));
    }
    let operator = ProtoFilterOperator::try_from(condition.operator)
        .map_err(|_| invalid_browse_argument("The filter operator is an unknown enum value"))?;
    let operator = match operator {
        ProtoFilterOperator::Eq => FilterOperator::Eq,
        ProtoFilterOperator::Ne => FilterOperator::Ne,
        ProtoFilterOperator::Lt => FilterOperator::Lt,
        ProtoFilterOperator::Le => FilterOperator::Le,
        ProtoFilterOperator::Gt => FilterOperator::Gt,
        ProtoFilterOperator::Ge => FilterOperator::Ge,
        ProtoFilterOperator::Like => FilterOperator::Like,
        ProtoFilterOperator::IsNull => FilterOperator::IsNull,
        ProtoFilterOperator::IsNotNull => FilterOperator::IsNotNull,
        ProtoFilterOperator::Unspecified => {
            return Err(invalid_browse_argument(
                "The filter operator is unspecified. Set an equality, comparison, LIKE, or IS NULL operator explicitly",
            ));
        }
    };

    // `IS NULL` / `IS NOT NULL` 忽略值；其余算子缺少比较值是非法请求。
    let value = if operator.requires_value() {
        let raw = condition.value.as_ref().ok_or_else(|| {
            invalid_browse_argument(format!(
                "The filter on column {} lacks a comparison value. Use the IS NULL operator to match NULL",
                condition.column
            ))
        })?;
        if raw.kind == ValueKind::Unspecified as i32 {
            return Err(invalid_browse_argument(format!(
                "The filter value for column {} has no type (VALUE_KIND_UNSPECIFIED)",
                condition.column
            )));
        }
        Some(mapping::value_from_proto(raw)?)
    } else {
        None
    };

    Ok(FilterCondition {
        column: condition.column.clone(),
        operator,
        value,
    })
}

/// 浏览参数非法的统一构造（`config.invalid` → `INVALID_ARGUMENT` + trailing metadata）。
fn invalid_browse_argument(message: impl Into<String>) -> Status {
    to_status(Error::invalid_argument(ErrorCode::CONFIG_INVALID, message))
}

fn ordering_to_proto(ordering: RowOrder) -> ProtoRowOrder {
    match ordering {
        RowOrder::PrimaryKeyAscending => ProtoRowOrder::PrimaryKeyAscending,
        RowOrder::Unstable => ProtoRowOrder::Unstable,
        RowOrder::RequestedSort => ProtoRowOrder::RequestedSort,
    }
}

fn total_kind_to_proto(kind: TotalKind) -> ProtoTotalKind {
    match kind {
        TotalKind::Unknown => ProtoTotalKind::Unknown,
        TotalKind::Estimate => ProtoTotalKind::Estimate,
        TotalKind::Exact => ProtoTotalKind::Exact,
    }
}

/// `total_rows` 只在 `total_kind != UNKNOWN` 时有意义；UNKNOWN 时固定回 0，
/// 不把驱动遗留的数字透出去让客户端误读。
fn total_rows_to_proto(page: &TablePage) -> u64 {
    if page.total_kind == TotalKind::Unknown {
        0
    } else {
        page.total_rows.unwrap_or(0)
    }
}

// 对象引用转换复用 `MetadataService` 的实现：两个域面对同一个 `ObjectRef`
// 契约，不能各写一份校验。

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_reasons_map_without_guessing() {
        assert_eq!(
            read_only_reason_to_proto(None),
            ProtoReadOnlyReason::Unspecified
        );
        assert_eq!(
            read_only_reason_to_proto(Some(ReadOnlyReason::NoPrimaryKey)),
            ProtoReadOnlyReason::NoPrimaryKey
        );
        assert_eq!(
            read_only_reason_to_proto(Some(ReadOnlyReason::DriverUnsupported)),
            ProtoReadOnlyReason::DriverUnsupported
        );
        assert_eq!(
            read_only_reason_to_proto(Some(ReadOnlyReason::ConnectionReadOnly)),
            ProtoReadOnlyReason::ConnectionReadOnly
        );
        // 枚举取值只追加：数值与既有语义不得变化（契约兼容）。
        assert_eq!(ProtoReadOnlyReason::Unspecified as i32, 0);
        assert_eq!(ProtoReadOnlyReason::NoPrimaryKey as i32, 1);
        assert_eq!(ProtoReadOnlyReason::DriverUnsupported as i32, 2);
        assert_eq!(ProtoReadOnlyReason::ConnectionReadOnly as i32, 3);
    }

    #[test]
    fn ordering_maps_to_contract_values() {
        assert_eq!(
            ordering_to_proto(RowOrder::PrimaryKeyAscending),
            ProtoRowOrder::PrimaryKeyAscending
        );
        assert_eq!(
            ordering_to_proto(RowOrder::Unstable),
            ProtoRowOrder::Unstable
        );
    }

    use crate::proto::common::v1::{
        ColumnValue, ValueKind, column_value::Value as ProtoColumnValue,
    };
    use crate::proto::services::v1::{
        ApplyRowChangesRequest, ColumnChange as ProtoColumnChange, PrimaryKeyValue,
        RowUpdate as ProtoRowUpdate,
    };
    use sqarvo_driver_api::PrimaryKeyColumn;

    fn primary_key() -> PrimaryKey {
        PrimaryKey::new(vec![
            PrimaryKeyColumn {
                name: "tenant".to_owned(),
                position: 1,
            },
            PrimaryKeyColumn {
                name: "id".to_owned(),
                position: 2,
            },
        ])
    }

    fn int(value: i64) -> ColumnValue {
        ColumnValue {
            kind: ValueKind::Int64 as i32,
            value: Some(ProtoColumnValue::Int64Value(value)),
            ..ColumnValue::default()
        }
    }

    fn text(value: &str) -> ColumnValue {
        ColumnValue {
            kind: ValueKind::Text as i32,
            value: Some(ProtoColumnValue::TextValue(value.to_owned())),
            ..ColumnValue::default()
        }
    }

    fn update_with_key(columns: [&str; 2]) -> ProtoRowUpdate {
        ProtoRowUpdate {
            key: Some(crate::proto::services::v1::RowKey {
                values: vec![
                    PrimaryKeyValue {
                        column: columns[0].to_owned(),
                        value: Some(int(1)),
                    },
                    PrimaryKeyValue {
                        column: columns[1].to_owned(),
                        value: Some(int(2)),
                    },
                ],
            }),
            changes: vec![ProtoColumnChange {
                column: "v".to_owned(),
                value: Some(text("sensitive_test_value")),
            }],
            expected_rows_affected: 0,
            original_values: Vec::new(),
        }
    }

    #[test]
    fn composite_key_must_be_given_in_primary_key_order() {
        let request = ApplyRowChangesRequest {
            updates: vec![update_with_key(["id", "tenant"])],
            ..ApplyRowChangesRequest::default()
        };
        let error = row_changes_from_proto(&request, &primary_key())
            .expect_err("主键列顺序不符必须拒绝，否则会定位到别的行");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        assert!(
            !error.message().contains("sensitive_test_value"),
            "错误文案不得回显变更值"
        );

        let request = ApplyRowChangesRequest {
            updates: vec![update_with_key(["tenant", "id"])],
            ..ApplyRowChangesRequest::default()
        };
        let changes = row_changes_from_proto(&request, &primary_key()).expect("顺序正确");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].key().values.len(), 2);
    }

    #[test]
    fn batch_is_clamped_before_converting_changes() {
        let request = ApplyRowChangesRequest {
            updates: (0..MAX_ROW_CHANGES_PER_BATCH + 7)
                .map(|_| update_with_key(["tenant", "id"]))
                .collect(),
            ..ApplyRowChangesRequest::default()
        };
        let changes = row_changes_from_proto(&request, &primary_key()).expect("转换");
        assert_eq!(changes.len(), MAX_ROW_CHANGES_PER_BATCH);
        let total = request.updates.len();
        assert_eq!(
            total.saturating_sub(MAX_ROW_CHANGES_PER_BATCH),
            7,
            "超限部分必须能作为 deferred_changes 回报"
        );
    }

    #[test]
    fn outcomes_map_to_contract_values() {
        assert_eq!(
            outcome_to_proto(&ChangeOutcome::Applied { rows_affected: 1 }),
            ProtoChangeOutcome::Applied
        );
        assert_eq!(
            outcome_to_proto(&ChangeOutcome::RowNotFound),
            ProtoChangeOutcome::RowNotFound
        );
        assert_eq!(
            outcome_to_proto(&ChangeOutcome::Conflict {
                expected: 1,
                actual: 2
            }),
            ProtoChangeOutcome::Conflict
        );
        assert_eq!(
            outcome_message(&ChangeOutcome::Applied { rows_affected: 1 }),
            String::new()
        );
        assert_ne!(outcome_message(&ChangeOutcome::RowNotFound), String::new());
    }

    // -----------------------------------------------------------------------
    // ADR 0022：浏览参数（offset / sort / filter / total）的映射与校验
    // -----------------------------------------------------------------------

    use crate::error::ERROR_CODE_METADATA_KEY;
    use crate::proto::services::v1::filter::Condition as ProtoFilterCondition;
    use tonic::Code;

    fn error_code_of(status: &Status) -> &str {
        status
            .metadata()
            .get(ERROR_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    /// 老客户端（一个新字段都不填）→ `offset = None`、无排序、无筛选、不请求总数，
    /// 且被 SPI 判定为 legacy 路径（行为与 v0.2.2 完全一致）。
    #[test]
    fn default_browse_request_is_the_v022_path() {
        let request = BrowseTableRequest::default();
        let options = browse_options_from_proto(&request).expect("空请求合法");
        assert!(options.is_legacy());
        assert_eq!(options.offset, None);
        assert_eq!(options.sort, Vec::<SortKey>::new());
        assert!(options.filter.is_none());
        assert!(!options.include_total);

        // 空的 `filter` message（而不是 None）也等价于不过滤。
        let request = BrowseTableRequest {
            filter: Some(ProtoFilter::default()),
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("空 filter 合法");
        assert!(options.filter.is_none());
        assert!(options.is_legacy());
    }

    /// `offset` 与 `page_token` 互斥：同时给出（`offset > 0`）必须是 `config.invalid`，
    /// 而不是「随便挑一个用」。offset = 0 在 proto3 里无法与未设置区分，等同未设置。
    #[test]
    fn offset_and_page_token_are_mutually_exclusive() {
        let request = BrowseTableRequest {
            offset: 10,
            page_token: "sqtoken-v1.***".to_owned(),
            ..BrowseTableRequest::default()
        };
        let status = browse_options_from_proto(&request).expect_err("互斥必须报错");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(error_code_of(&status), "config.invalid");
        assert!(status.message().contains("either offset"));
        // 文案面向用户：不回显游标内容。
        assert!(!status.message().contains("sqtoken"));

        // 只有 offset：走 offset 路径，不请求总数时仍是 legacy 维度之外的新路径。
        let request = BrowseTableRequest {
            offset: 10,
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("单独 offset 合法");
        assert_eq!(options.offset, Some(10));
        assert!(!options.is_legacy());

        // offset = 0 + 游标：等价于未设置 offset，不报错（老客户端行为不变）。
        let request = BrowseTableRequest {
            page_token: "sqtoken-v1.***".to_owned(),
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("offset=0 等同未设置");
        assert_eq!(options.offset, None);
        assert!(options.is_legacy());
    }

    #[test]
    fn sort_keys_require_column_and_explicit_direction() {
        let request = BrowseTableRequest {
            sort: vec![ProtoSortKey {
                column: "created_at".to_owned(),
                direction: ProtoSortDirection::Desc as i32,
            }],
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("合法排序键");
        assert!(options.has_requested_sort());
        assert_eq!(options.sort[0].column, "created_at");
        assert_eq!(options.sort[0].direction, SortDirection::Desc);
        // 有排序时 ordering 必须是 ROW_ORDER_REQUESTED_SORT。
        assert_eq!(
            ordering_to_proto(RowOrder::RequestedSort),
            ProtoRowOrder::RequestedSort
        );

        for (column, direction) in [
            ("", ProtoSortDirection::Asc as i32),
            ("id", ProtoSortDirection::Unspecified as i32),
            ("id", 99),
        ] {
            let request = BrowseTableRequest {
                sort: vec![ProtoSortKey {
                    column: column.to_owned(),
                    direction,
                }],
                ..BrowseTableRequest::default()
            };
            let status = browse_options_from_proto(&request)
                .expect_err("空列名 / 未指定 / 未知方向必须拒绝");
            assert_eq!(status.code(), Code::InvalidArgument);
            assert_eq!(error_code_of(&status), "config.invalid");
        }
    }

    #[test]
    fn filter_conditions_are_mapped_without_sql_text() {
        let request = BrowseTableRequest {
            filter: Some(ProtoFilter {
                conditions: vec![
                    ProtoFilterCondition {
                        column: "name".to_owned(),
                        operator: ProtoFilterOperator::Like as i32,
                        value: Some(text("a%")),
                    },
                    ProtoFilterCondition {
                        column: "deleted_at".to_owned(),
                        operator: ProtoFilterOperator::IsNull as i32,
                        // IS NULL 忽略值。
                        value: None,
                    },
                ],
            }),
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("过滤条件合法");
        let filter = options.filter.expect("非空 filter");
        assert_eq!(filter.conditions.len(), 2);
        assert_eq!(filter.conditions[0].operator, FilterOperator::Like);
        assert_eq!(
            filter.conditions[0].value,
            Some(sqarvo_driver_api::Value::Text("a%".to_owned()))
        );
        assert_eq!(filter.conditions[1].operator, FilterOperator::IsNull);
        assert_eq!(filter.conditions[1].value, None);

        // 需要值的算子缺少值 → config.invalid，且文案不回显任何值。
        let request = BrowseTableRequest {
            filter: Some(ProtoFilter {
                conditions: vec![ProtoFilterCondition {
                    column: "name".to_owned(),
                    operator: ProtoFilterOperator::Eq as i32,
                    value: None,
                }],
            }),
            ..BrowseTableRequest::default()
        };
        let status = browse_options_from_proto(&request).expect_err("缺少比较值必须拒绝");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(error_code_of(&status), "config.invalid");

        // 未指定 / 未知算子同样拒绝，不猜默认算子。
        for operator in [ProtoFilterOperator::Unspecified as i32, 99] {
            let request = BrowseTableRequest {
                filter: Some(ProtoFilter {
                    conditions: vec![ProtoFilterCondition {
                        column: "name".to_owned(),
                        operator,
                        value: Some(text("x")),
                    }],
                }),
                ..BrowseTableRequest::default()
            };
            let status = browse_options_from_proto(&request).expect_err("未知算子必须拒绝");
            assert_eq!(status.code(), Code::InvalidArgument);
            assert_eq!(error_code_of(&status), "config.invalid");
        }
    }

    /// 总数三态映射：UNKNOWN 时不透出数字；ESTIMATE / EXACT 如实回传。
    #[test]
    fn total_rows_are_only_meaningful_with_a_known_kind() {
        assert_eq!(
            total_kind_to_proto(TotalKind::Unknown),
            ProtoTotalKind::Unknown
        );
        assert_eq!(
            total_kind_to_proto(TotalKind::Estimate),
            ProtoTotalKind::Estimate
        );
        assert_eq!(total_kind_to_proto(TotalKind::Exact), ProtoTotalKind::Exact);

        let page = TablePage {
            columns: Vec::new(),
            rows: Vec::new(),
            next_page_token: None,
            has_more: false,
            read_only: true,
            read_only_reason: None,
            ordering: RowOrder::RequestedSort,
            total_rows: Some(42),
            total_kind: TotalKind::Exact,
            total_skipped: false,
        };
        assert_eq!(total_rows_to_proto(&page), 42);

        let unknown = TablePage {
            total_kind: TotalKind::Unknown,
            ..page
        };
        assert_eq!(
            total_rows_to_proto(&unknown),
            0,
            "UNKNOWN 时不得透出遗留数字"
        );
    }

    /// 计数超时（#127）：`timeout_millis = 0` → 服务端默认值；显式值原样下传，
    /// 上限在 SPI 层钳制。跳过标记与 `UNKNOWN` 必须一起出现。
    #[test]
    fn count_timeout_and_skip_flag_are_forwarded() {
        // 0 = 未设置：交给驱动默认值（2 秒），不是「无超时」。
        let request = BrowseTableRequest {
            include_total: true,
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("默认超时合法");
        assert_eq!(options.total_timeout, None);
        assert_eq!(
            options.effective_total_timeout(),
            sqarvo_driver_api::DEFAULT_COUNT_TIMEOUT
        );
        // 只带 include_total 仍是 v0.2.3 路径（要计数），不能落回老路径。
        assert!(!options.is_legacy());

        let request = BrowseTableRequest {
            include_total: true,
            timeout_millis: 1_500,
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("显式超时合法");
        assert_eq!(
            options.total_timeout,
            Some(std::time::Duration::from_millis(1_500))
        );
        assert_eq!(
            options.effective_total_timeout(),
            std::time::Duration::from_millis(1_500)
        );

        // 荒谬的大值按上限钳制，不报错：超时是保护，不是参数错误。
        let request = BrowseTableRequest {
            include_total: true,
            timeout_millis: u32::MAX,
            ..BrowseTableRequest::default()
        };
        let options = browse_options_from_proto(&request).expect("超上限也不报错");
        assert_eq!(
            options.effective_total_timeout(),
            sqarvo_driver_api::MAX_COUNT_TIMEOUT
        );

        // 超时与「没请求计数」无关：老客户端不填 timeout_millis 时行为完全不变。
        let legacy = browse_options_from_proto(&BrowseTableRequest::default()).expect("空请求合法");
        assert!(legacy.is_legacy());
        assert_eq!(legacy.total_timeout, None);

        // 跳过时必须没有总数：两者一起出现才允许界面显示「已跳过统计」。
        let skipped = TablePage {
            columns: Vec::new(),
            rows: Vec::new(),
            next_page_token: None,
            has_more: false,
            read_only: false,
            read_only_reason: None,
            ordering: RowOrder::PrimaryKeyAscending,
            total_rows: None,
            total_kind: TotalKind::Unknown,
            total_skipped: true,
        };
        assert!(skipped.total_skipped);
        assert_eq!(total_rows_to_proto(&skipped), 0);
        assert_eq!(
            total_kind_to_proto(skipped.total_kind),
            ProtoTotalKind::Unknown,
            "跳过统计必须是 UNKNOWN，不得伪称 EXACT/ESTIMATE"
        );
    }
}
