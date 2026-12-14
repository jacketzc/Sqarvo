//! 表数据浏览 gRPC 端到端测试（#46）：真实 UDS + 临时 SQLite 库。
//!
//! 证明 `TableDataService.BrowseTable` 已经接到驱动、注册进 `Services`，而不是
//! 停留在 `UNIMPLEMENTED`：
//!
//! 1. 分页翻完 1200 行，主键集合与全集相等（无重复、无遗漏），页大小与
//!    `has_more` 一致；列元数据与 `GetColumns` 完全一致（同一路径）；
//! 2. 页大小 0 → 默认 100，超过 500 → 钳制（不报错）；
//! 3. 无主键表：`read_only = true` + `READ_ONLY_REASON_NO_PRIMARY_KEY` +
//!    `ROW_ORDER_UNSTABLE`，且不返回继续游标；
//! 4. 非法游标：`INVALID_ARGUMENT` + `table_data.cursor_invalid`，不回退第一页；
//! 5. 不存在的表：`NOT_FOUND`；
//! 6. `ApplyRowChanges` 明确 `UNIMPLEMENTED`（#47 未实现），绝不伪装成功。
//!
//! 失败时的定位方式：每个 RPC 都经 [`stage`] 包装，panic 信息里带阶段名、gRPC
//! 状态码与 `sqarvo-error-code`。

#![cfg(unix)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use http::Uri;
use hyper_util::rt::TokioIo;
use sqarvo_common::ErrorCode;
use sqarvo_connection::SessionManager;
use sqarvo_driver_api::BrowseOptions;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::AuthToken;
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::auth::TOKEN_METADATA_KEY;
use sqarvo_rpc_server::proto::common::v1::{
    ColumnValue, DecimalValue, ValueKind, column_value::Value as ProtoColumnValue,
};
use sqarvo_rpc_server::proto::services::v1::{
    ApplyRowChangesRequest, BeginTransactionRequest, BrowseTableRequest,
    CancelTableSnapshotRequest, ChangeOutcome, ColumnChange, ConnectRequest, ConnectionParams,
    DisconnectRequest, ExecuteQueryRequest, GetColumnsRequest, ObjectKind, ObjectRef,
    PrimaryKeyValue, ReadOnlyReason, RowDelete, RowKey, RowOrder, RowUpdate, TransactionRef,
    connection_service_client::ConnectionServiceClient,
    metadata_service_client::MetadataServiceClient, query_service_client::QueryServiceClient,
    table_data_service_client::TableDataServiceClient,
    transaction_service_client::TransactionServiceClient,
};
use sqarvo_rpc_server::{LocalListener, Services, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
use tower::service_fn;

struct TableDataServer {
    dir: Option<TempDir>,
    socket: PathBuf,
    database: PathBuf,
    token: AuthToken,
    sessions: Arc<SessionManager>,
    shutdown: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<sqarvo_common::Result<()>>,
}

impl TableDataServer {
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let socket = dir.path().join("backend.sock");
        let database = dir.path().join("table-data.db");
        let token = AuthToken::generate();

        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let sessions = Arc::new(SessionManager::new(Arc::clone(&registry)));
        let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
        let credentials: Arc<dyn sqarvo_local_store::CredentialStore> =
            Arc::new(sqarvo_local_store::MemoryCredentialStore::new());
        let services = Services::new(Arc::clone(&sessions), registry, queries, credentials);

        let listener = LocalListener::bind_unix(&socket).expect("绑定 UDS");
        let (shutdown, receiver) = oneshot::channel();
        let handle = tokio::spawn(serve(listener, token.clone(), services, async move {
            let _ = receiver.await;
        }));

        Self {
            dir: Some(dir),
            socket,
            database,
            token,
            sessions,
            shutdown: Some(shutdown),
            handle,
        }
    }

    fn params(&self) -> ConnectionParams {
        ConnectionParams {
            driver_id: "sqlite".to_owned(),
            host: self.database.display().to_string(),
            ..ConnectionParams::default()
        }
    }

    async fn channel(&self) -> Channel {
        let path = self.socket.clone();
        Endpoint::from_static("http://[::]:50051")
            .connect_with_connector(service_fn(move |_: Uri| {
                let path = path.clone();
                async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
            }))
            .await
            .expect("连接 UDS")
    }

    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let joined = tokio::time::timeout(Duration::from_secs(10), self.handle)
            .await
            .expect("服务在超时前退出")
            .expect("服务任务未 panic");
        joined.expect("服务正常退出");
        assert_eq!(self.sessions.active_count().await, 0);
        drop(self.dir.take());
    }
}

fn auth(token: AuthToken) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone {
    move |mut request: Request<()>| {
        let value = token.expose().parse().expect("token 是合法 metadata");
        request.metadata_mut().insert(TOKEN_METADATA_KEY, value);
        Ok(request)
    }
}

fn stage<T>(name: &str, result: Result<tonic::Response<T>, Status>) -> T {
    match result {
        Ok(response) => response.into_inner(),
        Err(status) => panic!(
            "阶段「{name}」失败：{:?}（{}），error_code={:?}",
            status.code(),
            status.message(),
            error_code_of(&status)
        ),
    }
}

fn error_code_of(status: &Status) -> Option<&str> {
    status
        .metadata()
        .get("sqarvo-error-code")
        .and_then(|value| value.to_str().ok())
}

fn table_ref(session_id: &str, name: &str) -> ObjectRef {
    ObjectRef {
        session_id: session_id.to_owned(),
        name: name.to_owned(),
        kind: ObjectKind::Table as i32,
        ..ObjectRef::default()
    }
}

fn browse_request(object: ObjectRef, page_size: u32, token: &str) -> BrowseTableRequest {
    BrowseTableRequest {
        object: Some(object),
        page_size,
        page_token: token.to_owned(),
        offset: 0,
        sort: Vec::new(),
        filter: None,
        include_total: false,
        // 0 = 服务端默认计数超时（#127）。
        timeout_millis: 0,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // 端到端链路按阶段串行验证，拆分会丢失顺序
async fn browse_table_pages_over_grpc_without_duplicates() {
    let server = TableDataServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries =
        QueryServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut metadata =
        MetadataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut table_data =
        TableDataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "table-data".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();

    for sql in [
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM seq WHERE x < 1200) \
         INSERT INTO items(id, label) SELECT x, 'row-' || x FROM seq",
        "CREATE TABLE notes(body TEXT, score INTEGER)",
        "INSERT INTO notes VALUES ('a', 1), ('b', 2), ('c', 3)",
    ] {
        stage(
            "Execute(DDL/DML)",
            queries
                .execute(ExecuteQueryRequest {
                    session_id: session_id.clone(),
                    sql: sql.to_owned(),
                    ..ExecuteQueryRequest::default()
                })
                .await,
        );
    }

    // ---- 1. 翻页：主键集合与全集相等 ----
    let mut seen: Vec<i64> = Vec::new();
    let mut token = String::new();
    let mut pages = 0_usize;
    let mut first_page_columns = Vec::new();
    loop {
        let response = stage(
            "BrowseTable",
            table_data
                .browse_table(browse_request(table_ref(&session_id, "items"), 500, &token))
                .await,
        );
        pages += 1;
        assert_eq!(
            response.ordering,
            RowOrder::PrimaryKeyAscending as i32,
            "有主键表必须声明主键升序"
        );
        // #47 让行编辑落地后，有主键表不再只读：可编辑 = read_only=false + 无只读原因。
        assert!(!response.read_only, "有主键表在行编辑落地后必须可编辑");
        assert_eq!(
            response.read_only_reason,
            ReadOnlyReason::Unspecified as i32,
            "可编辑时不得给出只读原因"
        );

        // 列元数据顺序与每行 values 一致。
        if pages == 1 {
            first_page_columns = response.columns.clone();
        } else {
            assert_eq!(response.columns, first_page_columns, "列元数据必须逐页一致");
        }
        assert_eq!(response.columns.len(), 2);
        for row in &response.rows {
            assert_eq!(row.values.len(), response.columns.len());
        }
        for row in &response.rows {
            let Some(ProtoColumnValue::Int64Value(id)) = row.values[0].value.as_ref() else {
                panic!("第一列必须是 int64：{:?}", row.values[0]);
            };
            seen.push(*id);
        }

        assert!(pages <= 10, "翻页未收敛");
        if response.next_page_token.is_empty() {
            assert!(!response.has_more, "没有游标时 has_more 必须为 false");
            break;
        }
        assert!(response.has_more, "有游标时 has_more 必须为 true");
        token = response.next_page_token;
    }

    assert_eq!(pages, 3, "1200 行按每页 500 应分 3 页");
    assert_eq!(seen.len(), 1200);
    let unique: BTreeSet<i64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "翻页出现重复主键");
    assert_eq!(
        unique,
        (1..=1200).collect::<BTreeSet<_>>(),
        "主键集合必须完整"
    );
    assert!(
        seen.windows(2).all(|pair| pair[0] < pair[1]),
        "跨页必须严格升序"
    );

    // ---- 2. 列元数据复用 GetColumns：名称、序号、类型一致 ----
    let from_metadata = stage(
        "GetColumns",
        metadata
            .get_columns(GetColumnsRequest {
                require_no_transaction: false,
                object: Some(table_ref(&session_id, "items")),
            })
            .await,
    );
    assert_eq!(first_page_columns, from_metadata.columns);

    // ---- 3. 页大小：0 → 默认 100；超过上限 → 钳制 500 ----
    let default_page = stage(
        "BrowseTable(default page size)",
        table_data
            .browse_table(browse_request(table_ref(&session_id, "items"), 0, ""))
            .await,
    );
    assert_eq!(default_page.rows.len(), 100);
    assert!(default_page.has_more);

    let capped = stage(
        "BrowseTable(clamped)",
        table_data
            .browse_table(browse_request(
                table_ref(&session_id, "items"),
                u32::MAX,
                "",
            ))
            .await,
    );
    assert_eq!(capped.rows.len(), 500, "页大小上限 500，越界钳制而不报错");

    // ---- 4. 无主键表：只读 + 无稳定排序 + 不签发游标 ----
    let notes = stage(
        "BrowseTable(no primary key)",
        table_data
            .browse_table(browse_request(table_ref(&session_id, "notes"), 100, ""))
            .await,
    );
    assert_eq!(notes.rows.len(), 3);
    assert!(notes.read_only);
    assert_eq!(
        notes.read_only_reason,
        ReadOnlyReason::NoPrimaryKey as i32,
        "只读原因必须是「无主键」"
    );
    assert_eq!(
        notes.ordering,
        RowOrder::Unstable as i32,
        "无主键表必须声明无稳定排序"
    );
    assert!(notes.next_page_token.is_empty(), "无主键表不签发游标");
    assert!(!notes.has_more, "无主键表不提供有意义的继续语义");

    // ---- 5. 非法游标：INVALID_ARGUMENT + table_data.cursor_invalid ----
    let valid_token = stage(
        "BrowseTable(first page for token)",
        table_data
            .browse_table(browse_request(table_ref(&session_id, "items"), 2, ""))
            .await,
    )
    .next_page_token;
    assert_ne!(valid_token, "");
    let mut tampered = valid_token.clone();
    let index = tampered
        .rfind(|c: char| c.is_ascii_hexdigit())
        .expect("十六进制");
    let replacement = if tampered.as_bytes()[index] == b'0' {
        '1'
    } else {
        '0'
    };
    tampered.replace_range(index..=index, &replacement.to_string());

    for candidate in [tampered, "not-a-cursor".to_owned()] {
        let status = table_data
            .browse_table(browse_request(
                table_ref(&session_id, "items"),
                2,
                &candidate,
            ))
            .await
            .expect_err("非法游标必须报错");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(
            error_code_of(&status),
            Some(ErrorCode::TABLE_DATA_CURSOR_INVALID.as_str())
        );
        assert!(
            !status.message().contains(&candidate),
            "错误文案不得回显游标原文"
        );
    }

    // ---- 6. 不存在的表：NOT_FOUND ----
    let missing = table_data
        .browse_table(browse_request(table_ref(&session_id, "absent"), 10, ""))
        .await
        .expect_err("不存在的表必须报错");
    assert_eq!(missing.code(), Code::NotFound);

    // ---- 7. 行编辑已接线：一次真实更新必须成功并影响 1 行 ----
    let applied = stage(
        "ApplyRowChanges(update)",
        table_data
            .apply_row_changes(ApplyRowChangesRequest {
                session_id: session_id.clone(),
                object: Some(table_ref(&session_id, "items")),
                updates: vec![update_row(pk(1), "label", text_value("row-1-edited"))],
                ..ApplyRowChangesRequest::default()
            })
            .await,
    );
    assert_eq!(applied.results.len(), 1);
    assert_eq!(
        applied.results[0].outcome,
        ChangeOutcome::Applied as i32,
        "行编辑必须真正落到驱动，不能停留在 UNIMPLEMENTED"
    );
    assert_eq!(applied.results[0].change_index, 0);
    assert_eq!(applied.total_rows_affected, 1);
    assert!(!applied.clamped);
    assert_eq!(applied.deferred_changes, 0);

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    server.stop().await;
}

/// #127：计数超时在真实 gRPC 链路上表现为「未统计」（`UNKNOWN` + `total_skipped`），
/// 本页数据完整，且不返回任何错误。
///
/// 用视图放大 `COUNT(*)` 成本（240 × 240 的笛卡尔积），1 ms 上界必然先到。
#[tokio::test]
async fn browse_table_reports_a_skipped_total_after_the_count_timeout() {
    let server = TableDataServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries =
        QueryServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut table_data =
        TableDataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "table-data-count-timeout".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();

    for sql in [
        "CREATE TABLE count_src(id INTEGER PRIMARY KEY, v INTEGER)",
        // 1000 × 1000 = 100 万行的交叉连接：1 ms 的计数预算在**任何**机器上都不可能完成，
        // 否则「超时」用例会因 CI 比本地快而偶发失败（实测 CI 用 240×240 时计数在 1 ms 内就跑完了）。
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM seq WHERE x < 1000) \
         INSERT INTO count_src(id, v) SELECT x, x FROM seq",
        "CREATE VIEW slow_view AS SELECT a.id AS id, a.v AS v FROM count_src a, count_src b",
    ] {
        stage(
            "Execute(DDL/DML)",
            queries
                .execute(ExecuteQueryRequest {
                    session_id: session_id.clone(),
                    sql: sql.to_owned(),
                    ..ExecuteQueryRequest::default()
                })
                .await,
        );
    }

    let slow_view = ObjectRef {
        session_id: session_id.clone(),
        name: "slow_view".to_owned(),
        kind: ObjectKind::View as i32,
        ..ObjectRef::default()
    };
    let mut request = browse_request(slow_view, 10, "");
    request.include_total = true;
    request.timeout_millis = 1;
    let response = stage(
        "BrowseTable(计数超时)",
        table_data.browse_table(request).await,
    );

    assert_eq!(
        response.total_kind,
        sqarvo_rpc_server::proto::services::v1::TotalKind::Unknown as i32,
        "超时必须是 UNKNOWN，不得伪称 EXACT/ESTIMATE"
    );
    assert!(
        response.total_skipped,
        "请求了却没统计完必须显式给出 total_skipped"
    );
    assert_eq!(response.total_rows, 0, "跳过时不得透出任何数字");
    assert_eq!(response.rows.len(), 10, "本页数据不受计数超时影响");
    assert_eq!(
        response.rows[0].values.len(),
        response.columns.len(),
        "列元数据与每行 cells 仍须对齐"
    );

    // 同一个会话再来一次正常计数：超时的中断不得残留。
    let mut counted = browse_request(table_ref(&session_id, "count_src"), 5, "");
    counted.include_total = true;
    let response = stage(
        "BrowseTable(正常计数)",
        table_data.browse_table(counted).await,
    );
    assert_eq!(
        response.total_kind,
        sqarvo_rpc_server::proto::services::v1::TotalKind::Exact as i32
    );
    assert_eq!(response.total_rows, 1000);
    assert!(!response.total_skipped);

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    server.stop().await;
}

// ---------------------------------------------------------------------------
// ApplyRowChanges（#47）
// ---------------------------------------------------------------------------

fn int_value(value: i64) -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Int64 as i32,
        value: Some(ProtoColumnValue::Int64Value(value)),
        ..ColumnValue::default()
    }
}

fn text_value(value: &str) -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Text as i32,
        value: Some(ProtoColumnValue::TextValue(value.to_owned())),
        ..ColumnValue::default()
    }
}

fn bytes_value(value: Vec<u8>) -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Bytes as i32,
        value: Some(ProtoColumnValue::BytesValue(value)),
        ..ColumnValue::default()
    }
}

fn null_value() -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Null as i32,
        ..ColumnValue::default()
    }
}

fn decimal_value(unscaled: &str, scale: i32) -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Decimal as i32,
        value: Some(ProtoColumnValue::DecimalValue(DecimalValue {
            unscaled_value: unscaled.to_owned(),
            scale,
        })),
        ..ColumnValue::default()
    }
}

fn truncated_text_value(value: &str) -> ColumnValue {
    ColumnValue {
        truncated: true,
        ..text_value(value)
    }
}

fn row_key(values: Vec<(&str, ColumnValue)>) -> RowKey {
    RowKey {
        values: values
            .into_iter()
            .map(|(column, value)| PrimaryKeyValue {
                column: column.to_owned(),
                value: Some(value),
            })
            .collect(),
    }
}

fn pk(id: i64) -> RowKey {
    row_key(vec![("id", int_value(id))])
}

fn update_row(key: RowKey, column: &str, value: ColumnValue) -> RowUpdate {
    RowUpdate {
        key: Some(key),
        changes: vec![ColumnChange {
            column: column.to_owned(),
            value: Some(value),
        }],
        expected_rows_affected: 0,
        original_values: Vec::new(),
    }
}

fn delete_row(key: RowKey) -> RowDelete {
    RowDelete {
        key: Some(key),
        expected_rows_affected: 0,
        original_values: Vec::new(),
    }
}

fn edit_request(
    session_id: &str,
    table: &str,
    updates: Vec<RowUpdate>,
    deletes: Vec<RowDelete>,
) -> ApplyRowChangesRequest {
    ApplyRowChangesRequest {
        session_id: session_id.to_owned(),
        object: Some(table_ref(session_id, table)),
        transaction_id: String::new(),
        query_id: String::new(),
        updates,
        deletes,
        acknowledge_risk: false,
        source_query_id: String::new(),
        browse_edit_proof: String::new(),
    }
}

/// 读取当前表第一页的原始单元格（测试表最多 600 行，一页足够）。
macro_rules! browse_rows {
    ($client:expr, $session:expr, $table:expr) => {{
        let page = stage(
            "BrowseTable(rows)",
            $client
                .browse_table(browse_request(table_ref($session, $table), 500, ""))
                .await,
        );
        page.rows
            .into_iter()
            .map(|row| row.values)
            .collect::<Vec<Vec<ColumnValue>>>()
    }};
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // 端到端守卫逐条串行验证，拆开会让每段重复建连
async fn apply_row_changes_edits_rows_and_enforces_guards() {
    let server = TableDataServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries =
        QueryServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut table_data =
        TableDataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut transactions =
        TransactionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "row-edits".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();

    for sql in [
        "CREATE TABLE edit (\
            id INTEGER PRIMARY KEY, name TEXT, amount TEXT, payload BLOB, stamp TEXT, nullable TEXT\
         )",
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM seq WHERE x < 600) \
         INSERT INTO edit(id, name, amount, payload, stamp, nullable) \
         SELECT x, 'row-' || x, '123.456', X'00FF10', '2026-11-05 01:02:03.456789', NULL FROM seq",
        "CREATE TABLE notes (body TEXT, score INTEGER)",
        "INSERT INTO notes VALUES ('a', 1)",
    ] {
        stage(
            "Execute(DDL/DML)",
            queries
                .execute(ExecuteQueryRequest {
                    session_id: session_id.clone(),
                    sql: sql.to_owned(),
                    ..ExecuteQueryRequest::default()
                })
                .await,
        );
    }

    // ---- 1. 更新 + 删除：逐行 APPLIED，索引与请求顺序一致 ----
    let response = stage(
        "ApplyRowChanges(update+delete)",
        table_data
            .apply_row_changes(edit_request(
                &session_id,
                "edit",
                vec![update_row(pk(1), "name", text_value("row-1-edit"))],
                vec![delete_row(pk(2))],
            ))
            .await,
    );
    assert_eq!(response.results.len(), 2);
    assert_eq!(response.results[0].change_index, 0);
    assert_eq!(response.results[0].outcome, ChangeOutcome::Applied as i32);
    assert_eq!(response.results[1].change_index, 1);
    assert_eq!(response.results[1].outcome, ChangeOutcome::Applied as i32);
    assert_eq!(response.total_rows_affected, 2);

    let rows = browse_rows!(table_data, &session_id, "edit");
    assert_eq!(
        rows[0][1].value,
        Some(ProtoColumnValue::TextValue("row-1-edit".to_owned())),
        "更新必须落库"
    );

    // ---- 2. 行已删除：ROW_NOT_FOUND，且不是整批错误 ----
    let response = stage(
        "ApplyRowChanges(deleted row)",
        table_data
            .apply_row_changes(edit_request(
                &session_id,
                "edit",
                vec![update_row(pk(2), "name", text_value("ghost"))],
                vec![],
            ))
            .await,
    );
    assert_eq!(
        response.results[0].outcome,
        ChangeOutcome::RowNotFound as i32
    );
    assert_eq!(response.total_rows_affected, 0);
    assert!(
        !response.results[0].message.is_empty(),
        "失败原因必须可展示"
    );

    // ---- 3. 类型往返：NULL、Decimal 文本、二进制、微秒时间戳 ----
    let response = stage(
        "ApplyRowChanges(types)",
        table_data
            .apply_row_changes(edit_request(
                &session_id,
                "edit",
                vec![RowUpdate {
                    key: Some(pk(3)),
                    changes: vec![
                        ColumnChange {
                            column: "nullable".to_owned(),
                            value: Some(null_value()),
                        },
                        ColumnChange {
                            column: "amount".to_owned(),
                            value: Some(decimal_value("98765432109876543210", 10)),
                        },
                        ColumnChange {
                            column: "payload".to_owned(),
                            value: Some(bytes_value(vec![0x00, 0x01, 0xFE, 0xFF])),
                        },
                        ColumnChange {
                            column: "stamp".to_owned(),
                            value: Some(text_value("2030-01-02 03:04:05.678901")),
                        },
                    ],
                    expected_rows_affected: 1,
                    original_values: Vec::new(),
                }],
                vec![],
            ))
            .await,
    );
    assert_eq!(response.total_rows_affected, 1);
    let rows = browse_rows!(table_data, &session_id, "edit");
    let row = rows
        .iter()
        .find(|row| row[0].value == Some(ProtoColumnValue::Int64Value(3)))
        .expect("第 3 行仍在");
    // SQLite 的 TEXT 列：Decimal 以十进制文本精确绑定（20 位有效数字，未经 f64）。
    assert_eq!(
        row[2].value,
        Some(ProtoColumnValue::TextValue(
            "9876543210.9876543210".to_owned()
        ))
    );
    assert_eq!(
        row[3].value,
        Some(ProtoColumnValue::BytesValue(vec![0x00, 0x01, 0xFE, 0xFF]))
    );
    assert_eq!(
        row[4].value,
        Some(ProtoColumnValue::TextValue(
            "2030-01-02 03:04:05.678901".to_owned()
        ))
    );
    assert_eq!(
        row[5].kind,
        ValueKind::Null as i32,
        "NULL 必须与空字符串区分"
    );

    // ---- 4. 截断值禁止写回（ADR 0007） ----
    let status = table_data
        .apply_row_changes(edit_request(
            &session_id,
            "edit",
            vec![update_row(pk(3), "name", truncated_text_value("row-3-pre"))],
            vec![],
        ))
        .await
        .expect_err("截断值必须被拒绝");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::TABLE_DATA_TRUNCATED_VALUE.as_str())
    );

    // ---- 5. 参数非法：空批次、主键列名/顺序不符、未知列 ----
    let status = table_data
        .apply_row_changes(edit_request(&session_id, "edit", vec![], vec![]))
        .await
        .expect_err("空批次必须拒绝");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::CONFIG_INVALID.as_str())
    );

    let wrong_key = row_key(vec![("id_wrong", int_value(3))]);
    let status = table_data
        .apply_row_changes(edit_request(
            &session_id,
            "edit",
            vec![update_row(wrong_key, "name", text_value("x"))],
            vec![],
        ))
        .await
        .expect_err("主键列不符必须拒绝");
    assert_eq!(status.code(), Code::InvalidArgument);

    let status = table_data
        .apply_row_changes(edit_request(
            &session_id,
            "edit",
            vec![update_row(pk(3), "no_such_column", text_value("x"))],
            vec![],
        ))
        .await
        .expect_err("未知列必须拒绝");
    assert_eq!(status.code(), Code::InvalidArgument);

    // ---- 6. 无主键表：FAILED_PRECONDITION + table_data.no_primary_key ----
    let status = table_data
        .apply_row_changes(edit_request(
            &session_id,
            "notes",
            vec![update_row(row_key(vec![]), "body", text_value("x"))],
            vec![],
        ))
        .await
        .expect_err("无主键表必须拒绝");
    assert_eq!(status.code(), Code::FailedPrecondition);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::TABLE_DATA_NO_PRIMARY_KEY.as_str())
    );

    // ---- 7. 风险阈值：101 行未确认 → confirmation_required；确认后通过 ----
    // 第 2 行已在前面删除，这里避开它，确保 101 条全部命中。
    let many: Vec<RowUpdate> = (3..=103)
        .map(|id| update_row(pk(id), "name", text_value("bulk")))
        .collect();
    let status = table_data
        .apply_row_changes(edit_request(&session_id, "edit", many.clone(), vec![]))
        .await
        .expect_err("超过阈值未确认必须拒绝");
    assert_eq!(status.code(), Code::FailedPrecondition);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::TABLE_DATA_CONFIRMATION_REQUIRED.as_str())
    );

    let mut acknowledged = edit_request(&session_id, "edit", many, vec![]);
    acknowledged.acknowledge_risk = true;
    let response = stage(
        "ApplyRowChanges(acknowledged)",
        table_data.apply_row_changes(acknowledged).await,
    );
    assert_eq!(response.total_rows_affected, 101);
    assert!(!response.clamped);

    // ---- 8. 批次上限：505 条 → 只执行 500，clamped + deferred_changes ----
    let too_many: Vec<RowUpdate> = (1..=505)
        .map(|id| update_row(pk(id), "name", text_value("clamped")))
        .collect();
    let mut request = edit_request(&session_id, "edit", too_many, vec![]);
    request.acknowledge_risk = true;
    let response = stage(
        "ApplyRowChanges(clamped)",
        table_data.apply_row_changes(request).await,
    );
    assert_eq!(response.results.len(), 500, "只执行前 500 条");
    assert!(response.clamped);
    assert_eq!(response.deferred_changes, 5);

    // ---- 9. 事务：未知事务 ID 拒绝，绝不为它自动提交 ----
    let status = table_data
        .apply_row_changes(ApplyRowChangesRequest {
            transaction_id: "00000000-0000-0000-0000-000000000000".to_owned(),
            ..edit_request(
                &session_id,
                "edit",
                vec![update_row(pk(1), "name", text_value("tx"))],
                vec![],
            )
        })
        .await
        .expect_err("未知事务必须拒绝");
    assert_eq!(status.code(), Code::NotFound);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::TRANSACTION_NOT_FOUND.as_str())
    );

    // ---- 10. 事务内提交 + 回滚：变更随事务消失 ----
    let transaction = stage(
        "Begin",
        transactions
            .begin(BeginTransactionRequest {
                session_id: session_id.clone(),
                isolation: 0,
                read_only: false,
            })
            .await,
    );
    let response = stage(
        "ApplyRowChanges(in transaction)",
        table_data
            .apply_row_changes(ApplyRowChangesRequest {
                transaction_id: transaction.transaction_id.clone(),
                ..edit_request(
                    &session_id,
                    "edit",
                    vec![update_row(pk(4), "name", text_value("in-tx"))],
                    vec![],
                )
            })
            .await,
    );
    assert_eq!(response.total_rows_affected, 1);
    stage(
        "Rollback",
        transactions
            .rollback(TransactionRef {
                transaction_id: transaction.transaction_id,
            })
            .await,
    );
    let rows = browse_rows!(table_data, &session_id, "edit");
    assert_ne!(
        rows.iter()
            .find(|row| row[0].value == Some(ProtoColumnValue::Int64Value(4)))
            .and_then(|row| row[1].value.clone()),
        Some(ProtoColumnValue::TextValue("in-tx".to_owned())),
        "回滚后事务内的变更必须消失"
    );

    // ---- 11. 只读事务：明确 table_data.read_only ----
    let read_only = stage(
        "Begin(read only)",
        transactions
            .begin(BeginTransactionRequest {
                session_id: session_id.clone(),
                isolation: 0,
                read_only: true,
            })
            .await,
    );
    let status = table_data
        .apply_row_changes(ApplyRowChangesRequest {
            transaction_id: read_only.transaction_id.clone(),
            ..edit_request(
                &session_id,
                "edit",
                vec![update_row(pk(4), "name", text_value("ro"))],
                vec![],
            )
        })
        .await
        .expect_err("只读事务必须拒绝写入");
    assert_eq!(status.code(), Code::FailedPrecondition);
    assert_eq!(
        error_code_of(&status),
        Some(ErrorCode::TABLE_DATA_READ_ONLY.as_str())
    );
    stage(
        "Rollback(read only)",
        transactions
            .rollback(TransactionRef {
                transaction_id: read_only.transaction_id,
            })
            .await,
    );

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    server.stop().await;
}

#[tokio::test]
async fn native_sqlite_references_keep_distinct_table_column_and_catalog_names() {
    use rusqlite::{Connection, OpenFlags};
    use sqarvo_rpc_server::proto::services::v1::{GetDdlRequest, SortDirection, SortKey};

    let server = TableDataServer::start();
    Connection::open(&server.database)
        .unwrap()
        .execute_batch(
            r#"CREATE TABLE "q1""items" (id INTEGER PRIMARY KEY, v INTEGER);
               CREATE TABLE " q1""items " (id INTEGER PRIMARY KEY, v INTEGER, " " INTEGER);
               INSERT INTO "q1""items" VALUES (1, 100);
               INSERT INTO " q1""items " VALUES (1, 200, 40), (2, 300, 20);"#,
        )
        .unwrap();

    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut metadata =
        MetadataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries =
        QueryServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut table_data =
        TableDataServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                params: Some(server.params()),
                ..ConnectRequest::default()
            })
            .await,
    );
    let session_id = connected.session_id;

    let target = table_ref(&session_id, " q1\"items ");
    let mut request = browse_request(target.clone(), 5, "");
    request.sort.push(SortKey {
        column: " ".into(),
        direction: SortDirection::Asc as i32,
    });
    let page = stage("BrowseTable", table_data.browse_table(request).await);
    assert_eq!(page.columns[2].name, " ");
    assert_eq!(page.rows[0].values[0], int_value(2));

    let report = stage(
        "ApplyRowChanges",
        table_data
            .apply_row_changes(edit_request(
                &session_id,
                &target.name,
                vec![update_row(pk(1), " ", int_value(41))],
                vec![],
            ))
            .await,
    );
    assert_eq!(report.results[0].outcome, ChangeOutcome::Applied as i32);

    let probe =
        Connection::open_with_flags(&server.database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let read = |sql| {
        probe
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(read(r#"SELECT v FROM "q1""items" WHERE id=1"#), 100);
    assert_eq!(read(r#"SELECT v FROM " q1""items " WHERE id=1"#), 200);
    assert_eq!(read(r#"SELECT " " FROM " q1""items " WHERE id=1"#), 41);

    stage(
        "Attach native catalogs",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: r#"ATTACH ':memory:' AS peer;
                         ATTACH ':memory:' AS " peer ";
                         CREATE TABLE peer.catalog_probe (plain INTEGER);
                         CREATE TABLE " peer ".catalog_probe (exact TEXT);"#
                    .into(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    let ddl = stage(
        "GetDdl from padded catalog",
        metadata
            .get_ddl(GetDdlRequest {
                object: Some(ObjectRef {
                    catalog: " peer ".into(),
                    ..table_ref(&session_id, "catalog_probe")
                }),
            })
            .await,
    );
    assert!(ddl.ddl.contains("exact TEXT"));

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id,
            })
            .await,
    );
    server.stop().await;
}

fn snapshot_request(
    object: ObjectRef,
) -> sqarvo_rpc_server::proto::services::v1::ReadTableSnapshotRequest {
    use sqarvo_rpc_server::proto::services::v1::{
        Filter, FilterOperator, ReadTableSnapshotRequest, SortDirection, SortKey, filter::Condition,
    };
    ReadTableSnapshotRequest {
        snapshot_id: String::new(),
        object: Some(object),
        page_size: 500,
        sort: vec![SortKey {
            column: "payload".into(),
            direction: SortDirection::Asc as i32,
        }],
        filter: Some(Filter {
            conditions: vec![Condition {
                column: "payload".into(),
                operator: FilterOperator::Eq as i32,
                value: Some(ColumnValue {
                    kind: ValueKind::Text as i32,
                    value: Some(ProtoColumnValue::TextValue("before".into())),
                    ..ColumnValue::default()
                }),
            }],
        }),
        include_ddl: true,
    }
}

async fn snapshot_rpc_assertions(
    server: &TableDataServer,
    params: ConnectionParams,
    catalog: &str,
) -> ObjectRef {
    use sqarvo_rpc_server::proto::services::v1::table_snapshot_event::Event;
    let channel = server.channel().await;
    let connected = stage(
        "Connect snapshot",
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()))
            .connect(ConnectRequest {
                params: Some(params),
                display_name: "synthetic export snapshot".into(),
                ..ConnectRequest::default()
            })
            .await,
    );
    let mut client =
        TableDataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut target = table_ref(&connected.session_id, "snapshot_keyed");
    target.catalog = catalog.into();
    let mut no_key = target.clone();
    no_key.name = "snapshot_no_key".into();
    let mut refused = stage(
        "Open no-key stream",
        client.read_table_snapshot(snapshot_request(no_key)).await,
    );
    let error = refused.message().await.unwrap_err();
    assert_eq!(error_code_of(&error), Some("table_data.no_primary_key"));

    let mut txns = TransactionServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let txn = stage(
        "Open caller transaction",
        txns.begin(BeginTransactionRequest {
            session_id: connected.session_id,
            read_only: true,
            ..BeginTransactionRequest::default()
        })
        .await,
    );
    let mut refused = stage(
        "Open snapshot during caller transaction",
        client
            .read_table_snapshot(snapshot_request(target.clone()))
            .await,
    );
    assert_eq!(
        error_code_of(&refused.message().await.unwrap_err()),
        Some("transaction.already_active")
    );
    stage(
        "Close caller transaction",
        txns.rollback(TransactionRef {
            transaction_id: txn.transaction_id,
        })
        .await,
    );

    let mut stream = stage(
        "Open snapshot stream",
        client
            .read_table_snapshot(snapshot_request(target.clone()))
            .await,
    );
    let mut ids = Vec::new();
    let mut pages = 0;
    let mut event = stream.message().await.unwrap().unwrap().event.unwrap();
    while let Event::Page(page) = event {
        assert_eq!(
            page.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "payload"]
        );
        if pages == 0 {
            assert!(page.ddl.unwrap().contains("snapshot_keyed"));
        } else {
            assert!(page.ddl.is_none());
        }
        ids.extend(page.rows.into_iter().map(|row| match row.values[0].value {
            Some(ProtoColumnValue::Int64Value(id)) => id,
            ref other => panic!("expected signed integer primary key, got {other:?}"),
        }));
        pages += 1;
        event = stream.message().await.unwrap().unwrap().event.unwrap();
    }
    assert!(matches!(event, Event::Completed(_)));
    assert!(stream.message().await.unwrap().is_none());
    assert_eq!(pages, 3);
    assert_eq!(ids, (1..=1202).collect::<Vec<_>>());
    target
}

async fn snapshot_concurrency_assertions(
    server: &TableDataServer,
    target: &ObjectRef,
    mutate: impl FnOnce() + Send + 'static,
) {
    use sqarvo_driver_api::{
        BrowseOptions, Filter, FilterCondition, FilterOperator, ObjectKind,
        ObjectRef as DomainObject, PageRequest, QualifiedName, SortDirection, SortKey, Value,
    };
    let session = target.session_id.parse().unwrap();
    let handle = server.sessions.acquire(&session).await.unwrap();
    let object = DomainObject {
        session_id: session,
        qualified_name: QualifiedName::new(Some(target.catalog.clone()), None, target.name.clone()),
        kind: ObjectKind::Table,
    };
    let mut first_page_mutation = Some(mutate);
    let mut ids = Vec::new();
    let mut pages = 0;
    let completed = handle
        .read_table_snapshot(
            &object,
            PageRequest {
                page_size: 500,
                page_token: None,
            },
            BrowseOptions {
                sort: vec![SortKey {
                    column: "payload".into(),
                    direction: SortDirection::Asc,
                }],
                filter: Some(Filter {
                    conditions: vec![FilterCondition {
                        column: "payload".into(),
                        operator: FilterOperator::Eq,
                        value: Some(Value::Text("before".into())),
                    }],
                }),
                ..BrowseOptions::default()
            },
            true,
            std::future::pending(),
            |page| {
                assert_eq!(
                    page.data
                        .columns
                        .iter()
                        .map(|column| column.name.as_str())
                        .collect::<Vec<_>>(),
                    ["id", "payload"]
                );
                if let Some(mutate) = first_page_mutation.take() {
                    let ddl = page.ddl.unwrap();
                    assert!(!ddl.contains("extra"));
                    mutate();
                }
                for row in page.data.rows {
                    let Value::Int(id) = row[0].value else {
                        panic!("expected signed primary key")
                    };
                    assert_eq!(row[1].value, Value::Text("before".into()));
                    ids.push(id);
                }
                pages += 1;
                std::future::ready(true)
            },
        )
        .await
        .unwrap();
    assert!(completed);
    assert_eq!(pages, 3);
    assert_eq!(ids, (1..=1202).collect::<Vec<_>>());

    let completed = handle
        .read_table_snapshot(
            &object,
            PageRequest {
                page_size: 500,
                page_token: None,
            },
            BrowseOptions::default(),
            false,
            std::future::pending(),
            |page| {
                assert_eq!(page.data.rows.len(), 500);
                std::future::ready(false)
            },
        )
        .await
        .unwrap();
    assert!(
        !completed,
        "a cancelled consumer must receive no completion receipt"
    );
}

async fn snapshot_sql(
    handle: &sqarvo_connection::SessionHandle,
    sql: &str,
) -> sqarvo_common::Result<Vec<sqarvo_driver_api::Row>> {
    let query_id = sqarvo_common::QueryId::new();
    let started = tokio::time::timeout(
        Duration::from_secs(3),
        handle.execute(sqarvo_driver_api::ExecuteRequest {
            query_id,
            sql: sql.into(),
            max_rows: Some(16),
            timeout: None,
        }),
    )
    .await
    .expect("snapshot fixture SQL exceeded its deadline")?;
    handle.close_query(&query_id).await?;
    Ok(started
        .first_batch
        .map_or_else(Vec::new, |batch| batch.rows))
}

async fn snapshot_handle(
    server: &TableDataServer,
    target: &ObjectRef,
) -> (
    sqarvo_connection::SessionHandle,
    sqarvo_driver_api::ObjectRef,
) {
    use sqarvo_driver_api::{ObjectKind, ObjectRef as DomainObject, QualifiedName};
    let session_id = target.session_id.parse().unwrap();
    let domain = DomainObject {
        session_id,
        qualified_name: QualifiedName::new(Some(target.catalog.clone()), None, target.name.clone()),
        kind: ObjectKind::Table,
    };
    (server.sessions.acquire(&session_id).await.unwrap(), domain)
}

async fn snapshot_row_count(
    handle: &sqarvo_connection::SessionHandle,
    object: &sqarvo_driver_api::ObjectRef,
    options: sqarvo_driver_api::BrowseOptions,
) -> sqarvo_common::Result<usize> {
    let mut count = 0;
    assert!(
        handle
            .read_table_snapshot(
                object,
                sqarvo_driver_api::PageRequest {
                    page_size: 500,
                    page_token: None
                },
                options,
                false,
                std::future::pending(),
                |page| {
                    count += page.data.rows.len();
                    std::future::ready(true)
                }
            )
            .await?
    );
    Ok(count)
}

async fn disconnect_snapshot(server: &TableDataServer, target: &ObjectRef) {
    let session = target.session_id.parse().unwrap();
    let handle = server.sessions.acquire(&session).await.unwrap();
    server
        .sessions
        .disconnect(&handle.summary().connection_id)
        .await
        .unwrap();
}

async fn verify_snapshot_cancel_acknowledges_release(server: &TableDataServer, target: &ObjectRef) {
    let (handle, object) = snapshot_handle(server, target).await;
    let holder = handle.clone();
    let (stop, cancelled) = oneshot::channel();
    let (first_page, reached) = oneshot::channel();
    let running = tokio::spawn(async move {
        let mut first_page = Some(first_page);
        holder
            .read_table_snapshot(
                &object,
                sqarvo_driver_api::PageRequest {
                    page_size: 1,
                    page_token: None,
                },
                BrowseOptions::default(),
                false,
                async {
                    let _ = cancelled.await;
                },
                |_| {
                    let _ = first_page.take().unwrap().send(());
                    std::future::pending()
                },
            )
            .await
    });
    reached.await.unwrap();

    let channel = server.channel().await;
    let mut data = TableDataServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let mut request = snapshot_request(target.clone());
    let snapshot_id = sqarvo_common::QueryId::new().to_string();
    request.snapshot_id.clone_from(&snapshot_id);
    let mut waiting = stage(
        "Open cancellable snapshot while the source is busy",
        data.read_table_snapshot(request).await,
    );
    stage(
        "Cancel a different snapshot ID",
        data.cancel_table_snapshot(CancelTableSnapshotRequest {
            snapshot_id: sqarvo_common::QueryId::new().to_string(),
        })
        .await,
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), waiting.message())
            .await
            .is_err()
    );
    stage(
        "Cancel the exact waiting snapshot",
        data.cancel_table_snapshot(CancelTableSnapshotRequest { snapshot_id })
            .await,
    );
    let error = tokio::time::timeout(Duration::from_secs(2), waiting.message())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code(), Code::Cancelled);
    assert_eq!(error_code_of(&error), Some("query.cancelled"));

    stop.send(()).unwrap();
    assert!(!running.await.unwrap().unwrap());
    let rows = snapshot_sql(&handle, "SELECT id FROM snapshot_keyed LIMIT 1")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn table_snapshot_sqlite_keeps_rows_and_definition_under_wal_writes() {
    let server = TableDataServer::start();
    let fixture = rusqlite::Connection::open(&server.database).unwrap();
    fixture
        .execute_batch(
            "PRAGMA journal_mode=WAL;
         CREATE TABLE snapshot_keyed(id INTEGER PRIMARY KEY, payload TEXT NOT NULL);
         WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<1202)
           INSERT INTO snapshot_keyed SELECT n, 'before' FROM seq;
         INSERT INTO snapshot_keyed VALUES(1203, 'excluded');
         CREATE TABLE snapshot_no_key AS SELECT * FROM snapshot_keyed;",
        )
        .unwrap();
    let target = snapshot_rpc_assertions(&server, server.params(), "main").await;
    verify_snapshot_cancel_acknowledges_release(&server, &target).await;
    let path = server.database.clone();
    snapshot_concurrency_assertions(&server, &target, move || {
        let writer = rusqlite::Connection::open(path).unwrap();
        writer
            .execute_batch(
                "BEGIN; DELETE FROM snapshot_keyed WHERE id=1;
             INSERT INTO snapshot_keyed VALUES(0,'after');
             UPDATE snapshot_keyed SET payload='after' WHERE id=1001;
             ALTER TABLE snapshot_keyed ADD COLUMN extra TEXT DEFAULT 'new'; COMMIT;",
            )
            .unwrap();
    })
    .await;
    assert_eq!(
        fixture
            .query_row(
                "SELECT payload || ':' || extra FROM snapshot_keyed WHERE id=1001",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "after:new"
    );
    fixture
        .execute_batch("ALTER TABLE snapshot_keyed ADD COLUMN after_cancel INT")
        .unwrap();
    let (handle, object) = snapshot_handle(&server, &target).await;
    snapshot_sql(&handle, "PRAGMA query_only=ON; PRAGMA busy_timeout=17000")
        .await
        .unwrap();
    assert_eq!(
        snapshot_row_count(&handle, &object, BrowseOptions::default())
            .await
            .unwrap(),
        1203
    );
    let mut no_key = object.clone();
    no_key.qualified_name.name = "snapshot_no_key".into();
    assert_eq!(
        snapshot_row_count(&handle, &no_key, BrowseOptions::default())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TABLE_DATA_NO_PRIMARY_KEY
    );
    for (pragma, expected) in [("PRAGMA query_only", 1), ("PRAGMA busy_timeout", 17_000)] {
        let rows = snapshot_sql(&handle, pragma).await.unwrap();
        assert_eq!(rows[0][0].value, sqarvo_driver_api::Value::Int(expected));
    }
    let insert = "INSERT INTO snapshot_keyed(id,payload) VALUES(7000,'caller write')";
    assert!(snapshot_sql(&handle, insert).await.is_err());
    let count = || {
        fixture
            .query_row(
                "SELECT count(*) FROM snapshot_keyed WHERE id=7000",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(count(), 0);
    snapshot_sql(&handle, "PRAGMA query_only=OFF")
        .await
        .unwrap();
    snapshot_sql(&handle, insert).await.unwrap();
    assert_eq!(count(), 1);
    disconnect_snapshot(&server, &target).await;
    server.stop().await;
}

fn maria_command() -> std::process::Command {
    let client = std::env::var_os("SQARVO_Q1_EXPORT_MARIA_CLIENT").expect("dedicated MariaDB CLI");
    let socket = PathBuf::from(
        std::env::var_os("SQARVO_Q1_EXPORT_MARIA_SOCKET").expect("dedicated MariaDB Unix socket"),
    );
    assert!(
        socket
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("q1-export-maria.")
    );
    let mut command = std::process::Command::new(client);
    command
        .args([
            "--no-defaults",
            "--protocol=SOCKET",
            "--user=root",
            "--batch",
            "--skip-column-names",
            "--socket",
        ])
        .arg(socket)
        .arg("--database=sqarvo_q1_export");
    command
}

fn maria_fixture(sql: &str) -> std::process::Output {
    maria_command().args(["--execute", sql]).output().unwrap()
}

fn maria_execute(sql: &str) -> String {
    let output = maria_fixture(sql);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
#[ignore = "requires the dedicated Q1 export MariaDB fixture"]
async fn table_snapshot_mariadb_keeps_innodb_rows_and_metadata_lock() {
    let server = TableDataServer::start();
    let port: u32 = std::env::var("SQARVO_Q1_EXPORT_MARIA_PORT")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        maria_execute("SELECT @@port, @@bind_address").trim(),
        format!("{port}\t127.0.0.1")
    );
    maria_execute(
        "SET GLOBAL TRANSACTION ISOLATION LEVEL READ COMMITTED;
         CREATE OR REPLACE TABLE snapshot_keyed(id INT PRIMARY KEY, payload VARCHAR(16) NOT NULL) ENGINE=InnoDB;
         INSERT INTO snapshot_keyed SELECT seq,'before' FROM seq_1_to_1202;
         INSERT INTO snapshot_keyed VALUES(1203, 'excluded');
         CREATE OR REPLACE TABLE snapshot_no_key ENGINE=InnoDB AS SELECT * FROM snapshot_keyed;
         CREATE OR REPLACE TABLE snapshot_myisam(id INT PRIMARY KEY) ENGINE=MyISAM;
         INSERT INTO snapshot_myisam SELECT seq FROM seq_1_to_1202;",
    );
    let params = ConnectionParams {
        driver_id: "mariadb".into(),
        host: "127.0.0.1".into(),
        port,
        database: "sqarvo_q1_export".into(),
        username: "q1_export_reader".into(),
        ..ConnectionParams::default()
    };
    let target = snapshot_rpc_assertions(&server, params.clone(), "sqarvo_q1_export").await;
    let channel = server.channel().await;
    let mut data = TableDataServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let mut nontransactional = target.clone();
    nontransactional.name = "snapshot_myisam".into();
    let mut refused = stage(
        "Open MyISAM stream",
        data.read_table_snapshot(snapshot_request(nontransactional))
            .await,
    );
    assert_eq!(
        error_code_of(&refused.message().await.unwrap_err()),
        Some("capability.unsupported")
    );

    verify_maria_snapshot_settings(&server, &target).await;
    verify_maria_generated_expressions(&server, &target).await;
    snapshot_concurrency_assertions(&server, &target, || {
        maria_execute(
            "START TRANSACTION; DELETE FROM snapshot_keyed WHERE id=1;
             INSERT INTO snapshot_keyed VALUES(0,'after');
             UPDATE snapshot_keyed SET payload='after' WHERE id=1001; COMMIT;",
        );
        let blocked = maria_fixture("SET SESSION lock_wait_timeout=1; ALTER TABLE snapshot_keyed ADD COLUMN extra VARCHAR(8)");
        assert!(!blocked.status.success(), "DDL bypassed the native snapshot metadata lock");
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("1205"));
    }).await;
    maria_execute("ALTER TABLE snapshot_keyed ADD COLUMN extra VARCHAR(8) DEFAULT 'new'");
    assert_eq!(
        maria_execute("SELECT CONCAT(payload,':',extra) FROM snapshot_keyed WHERE id=1001").trim(),
        "after:new"
    );
    disconnect_snapshot(&server, &target).await;
    verify_maria_cancel_in_flight(&server, params.clone(), true).await;
    verify_maria_cancel_in_flight(&server, params.clone(), false).await;
    verify_maria_snapshot_original_socket(&server, params.clone()).await;
    verify_maria_disconnect_during_snapshot_retirement(&server, params).await;
    server.stop().await;
}

async fn verify_maria_snapshot_settings(server: &TableDataServer, target: &ObjectRef) {
    use sqarvo_driver_api::Value;
    let (handle, object) = snapshot_handle(server, target).await;
    snapshot_sql(
        &handle,
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    )
    .await
    .unwrap();
    snapshot_sql(
        &handle,
        "SET SESSION max_statement_time=2.5, lock_wait_timeout=12",
    )
    .await
    .unwrap();
    for mode in [1, 2] {
        snapshot_sql(&handle, &format!("SET SESSION completion_type={mode}"))
            .await
            .unwrap();
        let before = snapshot_sql(&handle, "SHOW SESSION VARIABLES WHERE Variable_name IN ('tx_isolation','transaction_isolation','max_statement_time','lock_wait_timeout','completion_type')").await.unwrap();
        assert_eq!(
            snapshot_row_count(&handle, &object, BrowseOptions::default())
                .await
                .unwrap(),
            1203
        );
        let after = snapshot_sql(&handle, "SHOW SESSION VARIABLES WHERE Variable_name IN ('tx_isolation','transaction_isolation','max_statement_time','lock_wait_timeout','completion_type')").await.unwrap();
        assert_eq!(before, after);
        let active = snapshot_sql(&handle, "SELECT CAST(@@SESSION.in_transaction AS SIGNED)")
            .await
            .unwrap();
        assert_eq!(active[0][0].value, Value::Int(0));
        assert_eq!(
            maria_execute("SELECT COUNT(*) FROM snapshot_keyed").trim(),
            "1203"
        );
    }
    snapshot_sql(&handle, "SET SESSION completion_type=0")
        .await
        .unwrap();

    eprintln!("Native CHAIN and RELEASE settings retained after two complete snapshots");
}

async fn verify_maria_generated_expressions(server: &TableDataServer, target: &ObjectRef) {
    use sqarvo_driver_api::{
        Filter, FilterCondition, FilterOperator, SortDirection, SortKey, Value,
    };
    let (handle, object) = snapshot_handle(server, target).await;
    maria_execute(
        "CREATE OR REPLACE TABLE snapshot_generated (
             id INT PRIMARY KEY,
             arithmetic INT AS (id * 2) VIRTUAL,
             composed INT AS (arithmetic + 1) VIRTUAL,
             stored_value INT AS (id * 3) PERSISTENT,
             volatile_value DOUBLE AS (RAND()) VIRTUAL,
             volatile_dependency DOUBLE AS (volatile_value + id) VIRTUAL
         ) ENGINE=InnoDB;
         INSERT INTO snapshot_generated(id) SELECT seq FROM seq_1_to_1202",
    );
    let mut generated = object.clone();
    generated.qualified_name.name = "snapshot_generated".into();
    let sorted = |name: &str| BrowseOptions {
        sort: vec![SortKey {
            column: name.into(),
            direction: SortDirection::Asc,
        }],
        ..BrowseOptions::default()
    };
    let filtered = |name: &str| BrowseOptions {
        filter: Some(Filter {
            conditions: vec![FilterCondition {
                column: name.into(),
                operator: FilterOperator::Ge,
                value: Some(Value::Int(3)),
            }],
        }),
        ..BrowseOptions::default()
    };
    for options in [
        sorted("volatile_value"),
        filtered("volatile_value"),
        sorted("volatile_dependency"),
    ] {
        assert_eq!(
            snapshot_row_count(&handle, &generated, options)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
    }
    assert_eq!(
        snapshot_row_count(&handle, &generated, sorted("composed"))
            .await
            .unwrap(),
        1202
    );
    assert_eq!(
        snapshot_row_count(&handle, &generated, filtered("stored_value"))
            .await
            .unwrap(),
        1202
    );
    assert_eq!(
        snapshot_row_count(&handle, &generated, filtered("arithmetic"))
            .await
            .unwrap(),
        1201
    );
}

async fn wait_for_maria_snapshot_state(physical_id: i64, condition: &str) {
    let query = format!(
        "SELECT count(*) FROM information_schema.PROCESSLIST WHERE ID={physical_id} AND ({condition})"
    );
    tokio::time::timeout(Duration::from_secs(4), async {
        while maria_execute(&query).trim() == "0" {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("MariaDB did not reach {condition}"));
}

fn hold_maria_snapshot_table_lock() -> std::process::Child {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let mut lock = maria_command()
        .arg("--unbuffered")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = lock.stdin.as_mut().unwrap();
    writeln!(input, "LOCK TABLES snapshot_keyed WRITE; SELECT 'locked';").unwrap();
    input.flush().unwrap();
    let mut marker = String::new();
    BufReader::new(lock.stdout.take().unwrap())
        .read_line(&mut marker)
        .unwrap();
    assert_eq!(marker.trim(), "locked");
    lock
}

async fn verify_maria_cancel_in_flight(
    server: &TableDataServer,
    params: ConnectionParams,
    setup: bool,
) {
    use sqarvo_driver_api::{PageRequest, Value};
    let mut locker = None;
    let name = if setup {
        locker = Some(hold_maria_snapshot_table_lock());
        "snapshot_keyed"
    } else {
        maria_execute(
            "CREATE OR REPLACE TABLE snapshot_slow (
                id INT PRIMARY KEY,
                hash_value VARCHAR(128) AS (SHA2(REPEAT(CONCAT(id,'q1'), 700000), 512)) VIRTUAL
             ) ENGINE=InnoDB;
             INSERT INTO snapshot_slow(id) SELECT seq FROM seq_1_to_600",
        );
        "snapshot_slow"
    };
    let channel = server.channel().await;
    let connected = stage(
        "Connect cancellable snapshot",
        ConnectionServiceClient::with_interceptor(channel, auth(server.token.clone()))
            .connect(ConnectRequest {
                params: Some(params),
                display_name: "cancellable synthetic MariaDB snapshot".into(),
                ..ConnectRequest::default()
            })
            .await,
    );
    let mut target = table_ref(&connected.session_id, name);
    target.catalog = "sqarvo_q1_export".into();
    let (handle, object) = snapshot_handle(server, &target).await;
    let rows = snapshot_sql(&handle, "SELECT CAST(CONNECTION_ID() AS SIGNED)")
        .await
        .unwrap();
    let Value::Int(physical_id) = rows[0][0].value else {
        panic!("expected connection ID")
    };
    let (stop, cancelled) = oneshot::channel();
    let producer = handle.clone();
    let reading = tokio::spawn(async move {
        producer
            .read_table_snapshot(
                &object,
                PageRequest {
                    page_size: 500,
                    page_token: None,
                },
                BrowseOptions::default(),
                false,
                async {
                    let _ = cancelled.await;
                },
                |_| std::future::ready(true),
            )
            .await
    });
    let condition = if setup {
        "STATE = 'Waiting for table metadata lock'"
    } else {
        "INFO LIKE 'SELECT %hash_value%FROM %snapshot_slow%'"
    };
    wait_for_maria_snapshot_state(physical_id, condition).await;
    stop.send(()).unwrap();
    let error = tokio::time::timeout(Duration::from_secs(2), reading)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code().as_str(), "table_data.snapshot_session_retired");
    assert!(
        tokio::time::timeout(Duration::from_secs(1), snapshot_sql(&handle, "SELECT 1"))
            .await
            .unwrap()
            .is_err(),
        "a retired actor must reject new native commands"
    );
    let remaining =
        format!("SELECT count(*) FROM information_schema.PROCESSLIST WHERE ID={physical_id}");
    tokio::time::timeout(Duration::from_secs(4), async {
        while maria_execute(&remaining).trim() != "0" {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the private MariaDB server must no longer hold this session");
    if let Some(mut lock) = locker {
        lock.stdin.take();
        assert!(lock.wait().unwrap().success());
    }
    eprintln!(
        "Cancelled the native {} operation and independently confirmed connection retirement",
        if setup { "setup" } else { "page" }
    );
    disconnect_snapshot(server, &target).await;
}

/// Route one connection to the real fixture. Any new dial takes a route
/// whose handshake fails. Strand the first connection mid-result.
struct StalledSnapshotRoute {
    port: u16,
    first_row_forwarded: oneshot::Receiver<()>,
    original_closed: oneshot::Receiver<()>,
    alternate_dialed: oneshot::Receiver<()>,
    relay: tokio::task::JoinHandle<()>,
}

impl StalledSnapshotRoute {
    async fn start(real_port: u16) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        let route = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let alternate = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = route.local_addr().unwrap().port();
        let (first_row, first_row_forwarded) = oneshot::channel();
        let (first_closed, original_closed) = oneshot::channel();
        let (alternate_attempt, alternate_dialed) = oneshot::channel();
        let relay = tokio::spawn(async move {
            let (client, _) = route.accept().await.unwrap();
            let upstream = TcpStream::connect(("127.0.0.1", real_port)).await.unwrap();
            let (mut client_read, mut client_write) = client.into_split();
            let (mut native_read, mut native_write) = upstream.into_split();
            let client_to_db = async {
                // EOF or reset confirms closure of the original transport.
                let _ = tokio::io::copy(&mut client_read, &mut native_write).await;
                let _ = native_write.shutdown().await;
                let _ = first_closed.send(());
            };
            let db_to_client = async {
                loop {
                    let mut header = [0; 4];
                    native_read.read_exact(&mut header).await.unwrap();
                    let len = u32::from_le_bytes([header[0], header[1], header[2], 0]);
                    let mut payload = vec![0; len as usize];
                    native_read.read_exact(&mut payload).await.unwrap();
                    client_write.write_all(&header).await.unwrap();
                    client_write.write_all(&payload).await.unwrap();
                    // Column packets do not contain this sentinel. Hide every
                    // result packet after the first actual row.
                    if payload
                        .windows(b"routing-sample".len())
                        .any(|bytes| bytes == b"routing-sample")
                    {
                        let _ = first_row.send(());
                        std::future::pending::<()>().await;
                        break;
                    }
                }
            };
            tokio::select! {
                () = client_to_db => {},
                () = db_to_client => {},
                accepted = route.accept() => {
                    let (mut control, _) = accepted.unwrap();
                    let _ = alternate_attempt.send(());
                    let mut wrong_server = TcpStream::connect(alternate.local_addr().unwrap()).await.unwrap();
                    let (failed_handshake, _) = alternate.accept().await.unwrap();
                    drop(failed_handshake);
                    let _ = tokio::io::copy_bidirectional(&mut control, &mut wrong_server).await;
                }
            }
        });
        Self {
            port,
            first_row_forwarded,
            original_closed,
            alternate_dialed,
            relay,
        }
    }
}

async fn verify_maria_snapshot_original_socket(
    server: &TableDataServer,
    mut params: ConnectionParams,
) {
    maria_execute(
        "CREATE OR REPLACE TABLE snapshot_routed (
            id INT PRIMARY KEY, payload VARCHAR(32) NOT NULL
         ) ENGINE=InnoDB;
         INSERT INTO snapshot_routed SELECT seq, 'routing-sample' FROM seq_1_to_1202",
    );
    let mut route = StalledSnapshotRoute::start(u16::try_from(params.port).unwrap()).await;
    params.port = u32::from(route.port);
    params.tls_mode = sqarvo_rpc_server::proto::services::v1::TlsMode::Disabled as i32;

    let channel = server.channel().await;
    let mut connection =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut data = TableDataServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Open MariaDB connection through the synthetic route",
        connection
            .connect(ConnectRequest {
                params: Some(params),
                display_name: "synthetic export routing fixture".into(),
                ..Default::default()
            })
            .await,
    );
    let mut object = table_ref(&connected.session_id, "snapshot_routed");
    object.catalog = "sqarvo_q1_export".into();
    let (handle, _) = snapshot_handle(server, &object).await;
    let native_id = match snapshot_sql(&handle, "SELECT CAST(CONNECTION_ID() AS SIGNED)")
        .await
        .unwrap()[0][0]
        .value
    {
        sqarvo_driver_api::Value::Int(id) => id,
        ref other => panic!("expected native connection ID, got {other:?}"),
    };
    let mut request = snapshot_request(object);
    request.filter = None;
    request.snapshot_id = sqarvo_common::QueryId::new().to_string();
    let id = request.snapshot_id.clone();
    let mut stream = stage(
        "Open snapshot stream",
        data.read_table_snapshot(request).await,
    );
    tokio::time::timeout(Duration::from_secs(5), route.first_row_forwarded)
        .await
        .unwrap()
        .unwrap();

    for _ in 0..2 {
        stage(
            "Cancel snapshot without dropping its stream",
            data.cancel_table_snapshot(CancelTableSnapshotRequest {
                snapshot_id: id.clone(),
            })
            .await,
        );
    }
    let next_command = tokio::spawn(async move { snapshot_sql(&handle, "SELECT 1").await });
    let retired = tokio::time::timeout(Duration::from_secs(2), stream.message())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(retired.code(), Code::Cancelled);
    assert_eq!(
        error_code_of(&retired),
        Some("table_data.snapshot_session_retired")
    );
    // The native closure must precede the cancellation acknowledgment.
    tokio::time::timeout(Duration::from_secs(1), route.original_closed)
        .await
        .unwrap()
        .unwrap();
    route.relay.await.unwrap();
    assert!(
        matches!(
            route.alternate_dialed.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ),
        "snapshot retirement dialed the alternate route"
    );

    assert!(
        next_command.await.unwrap().is_err(),
        "a new command entered the retiring session"
    );
    let registry_id = connected.session_id.parse().unwrap();
    assert!(server.sessions.acquire(&registry_id).await.is_err());
    let query = format!("SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID={native_id}");
    tokio::time::timeout(Duration::from_secs(3), async {
        while maria_execute(&query).trim() != "0" {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the real server still held the original transport");
    maria_execute(
        "SET SESSION lock_wait_timeout=1; ALTER TABLE snapshot_routed ADD COLUMN released INT",
    );
    eprintln!(
        "Mid-result cancel closed the original socket, released its metadata lock, and never dialed the alternate route"
    );
}

async fn verify_maria_disconnect_during_snapshot_retirement(
    server: &TableDataServer,
    mut params: ConnectionParams,
) {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let mut route = StalledSnapshotRoute::start(u16::try_from(params.port).unwrap()).await;
    params.port = u32::from(route.port);
    params.tls_mode = sqarvo_rpc_server::proto::services::v1::TlsMode::Disabled as i32;
    let channel = server.channel().await;
    let mut connection =
        ConnectionServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Connect to the stalled MariaDB snapshot route",
        connection
            .connect(ConnectRequest {
                params: Some(params),
                display_name: "synthetic snapshot Disconnect race".into(),
                ..Default::default()
            })
            .await,
    );
    let mut target = table_ref(&connected.session_id, "snapshot_routed");
    target.catalog = "sqarvo_q1_export".into();
    let (handle, object) = snapshot_handle(server, &target).await;
    let (stop, cancelled) = oneshot::channel();
    let mut reading = std::pin::pin!(handle.read_table_snapshot(
        &object,
        sqarvo_driver_api::PageRequest {
            page_size: 500,
            page_token: None
        },
        BrowseOptions::default(),
        false,
        async {
            let _ = cancelled.await;
        },
        |_| std::future::ready(true),
    ));
    tokio::select! {
        result = reading.as_mut() => panic!("snapshot exited before the native row stalled: {result:?}"),
        reached = tokio::time::timeout(Duration::from_secs(5), route.first_row_forwarded) => {
            reached.unwrap().unwrap();
        }
    }
    stop.send(()).unwrap();
    poll_fn(|cx| {
        // Advance cancellation through admission closure into the actor join.
        assert!(reading.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;

    let mut repeated_connection = connection.clone();
    let mut after_close = connection.clone();
    let mut closing = std::pin::pin!(connection.disconnect(DisconnectRequest {
        connection_id: connected.connection_id.clone(),
    }));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), closing.as_mut())
            .await
            .is_err(),
        "Disconnect acknowledged the closed admission flag before native teardown"
    );

    let request = DisconnectRequest {
        connection_id: connected.connection_id,
    };
    let mut repeated = std::pin::pin!(repeated_connection.disconnect(request.clone()));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), repeated.as_mut())
            .await
            .is_err(),
        "Repeated Disconnect reported release before the native transport finished closing"
    );

    let (cancelled, disconnected, repeated, socket_closed) =
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(reading, closing, repeated, route.original_closed)
        })
        .await
        .unwrap();
    assert_eq!(
        cancelled.unwrap_err().code(),
        ErrorCode::TABLE_SNAPSHOT_SESSION_RETIRED
    );
    stage(
        "Disconnect acknowledged native snapshot teardown",
        disconnected,
    );
    stage("Repeated Disconnect shared native teardown", repeated);
    let removed = after_close.disconnect(request).await.unwrap_err();
    assert_eq!(removed.code(), tonic::Code::NotFound);
    socket_closed.unwrap();
    route.relay.await.unwrap();
    assert!(matches!(
        route.alternate_dialed.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    maria_execute(
        "SET SESSION lock_wait_timeout=1; ALTER TABLE snapshot_routed ADD COLUMN released_after_disconnect INT",
    );
    eprintln!(
        "Both Disconnect requests waited for the cancelled snapshot's original native transport"
    );
}

#[tokio::test]
async fn table_snapshot_sqlite_cancel_retires_locked_setup() {
    use std::future::Future;
    let server = TableDataServer::start();
    let locker = rusqlite::Connection::open(&server.database).unwrap();
    locker
        .execute_batch("CREATE TABLE locked_snapshot(id INTEGER PRIMARY KEY)")
        .unwrap();
    let channel = server.channel().await;
    let mut connection =
        ConnectionServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Connect cancellable SQLite snapshot",
        connection
            .connect(ConnectRequest {
                params: Some(server.params()),
                display_name: "cancellable synthetic SQLite snapshot".into(),
                ..ConnectRequest::default()
            })
            .await,
    );
    let mut target = table_ref(&connected.session_id, "locked_snapshot");
    target.catalog = "main".into();
    let (handle, object) = snapshot_handle(&server, &target).await;
    snapshot_sql(&handle, "PRAGMA busy_timeout=60000")
        .await
        .unwrap();
    locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let (stop, cancelled) = oneshot::channel();
    let mut reading = std::pin::pin!(handle.read_table_snapshot(
        &object,
        sqarvo_driver_api::PageRequest {
            page_size: 500,
            page_token: None
        },
        BrowseOptions::default(),
        false,
        async {
            let _ = cancelled.await;
        },
        |_| std::future::ready(true),
    ));
    std::future::poll_fn(|cx| {
        // The idle lease can be acquired immediately and SQLite's actor has an
        // in-flight request that cannot read while the writer holds this lock.
        assert!(reading.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    stop.send(()).unwrap();
    let (snapshot, disconnected) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            reading,
            connection.disconnect(DisconnectRequest {
                connection_id: connected.connection_id,
            })
        )
    })
    .await
    .unwrap();
    stage(
        "Disconnect while cancelling native SQLite setup",
        disconnected,
    );
    let error = snapshot.unwrap_err();
    assert_eq!(error.code().as_str(), "table_data.snapshot_session_retired");
    assert!(
        tokio::time::timeout(Duration::from_secs(1), snapshot_sql(&handle, "SELECT 1"))
            .await
            .unwrap()
            .is_err()
    );
    locker
        .execute_batch("ROLLBACK; ALTER TABLE locked_snapshot ADD COLUMN after_cancel TEXT")
        .unwrap();
    server.stop().await;
}
