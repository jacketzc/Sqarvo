//! SQLite gRPC 端到端测试（M2 #15）：Unix 使用 UDS，Windows 使用回环 TCP。
//!
//! 这些用例证明「传输 → 认证 → 服务 → 会话管理 → 驱动 → SQLite」整条链路连通，
//! 而不只是各层单元测试通过。全部使用临时目录与合成数据，不依赖网络或外部数据库。
//!
//! 失败时的定位方式：每个 RPC 都经 [`stage`] 包装，panic 信息里带有阶段名与 gRPC 状态码。

#![cfg(any(unix, windows))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use http::Uri;
#[cfg(unix)]
use hyper_util::rt::TokioIo;
use sqarvo_common::ErrorCode;
use sqarvo_connection::SessionManager;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::AuthToken;
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::auth::TOKEN_METADATA_KEY;
use sqarvo_rpc_server::proto::common::v1::{Empty, column_value};
use sqarvo_rpc_server::proto::services::v1::{
    CancelQueryRequest, CatalogKind, CloseQueryRequest, ConnectRequest, ConnectionParams,
    ConnectionProfile, DisconnectRequest, ExecuteQueryRequest, ExecuteQueryResponse,
    ExecuteScriptRequest, FetchBatchRequest, FetchBatchResponse, GetSessionContextRequest,
    SaveProfileRequest, SetSessionContextRequest,
    connection_profile_service_client::ConnectionProfileServiceClient,
    connection_service_client::ConnectionServiceClient, query_service_client::QueryServiceClient,
    system_service_client::SystemServiceClient,
};
use sqarvo_rpc_server::{LocalListener, PROTOCOL_VERSION, Services, serve};
use tempfile::TempDir;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
#[cfg(unix)]
use tower::service_fn;

/// 取消生效的验收上限。
const CANCEL_DEADLINE: Duration = Duration::from_secs(2);

/// 端到端测试服务：真实本地传输、临时 SQLite 文件、可观测的会话与查询登记表。
struct E2eServer {
    dir: Option<TempDir>,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(windows)]
    address: std::net::SocketAddr,
    database: PathBuf,
    token: AuthToken,
    sessions: Arc<SessionManager>,
    queries: Arc<QueryRegistry>,
    shutdown: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<sqarvo_common::Result<()>>,
}

impl E2eServer {
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("创建临时目录");
        #[cfg(unix)]
        let socket = dir.path().join("backend.sock");
        let database = dir.path().join("e2e.db");
        let token = AuthToken::generate();

        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let sessions = Arc::new(SessionManager::new(Arc::clone(&registry)));
        let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
        // SQLite 用例不涉及密码，注入空的内存存储即可（Services 只有一个构造入口）。
        let credentials: Arc<dyn sqarvo_local_store::CredentialStore> =
            Arc::new(sqarvo_local_store::MemoryCredentialStore::new());
        let services = Services::new(
            Arc::clone(&sessions),
            registry,
            Arc::clone(&queries),
            Arc::clone(&credentials),
        );

        let paths = sqarvo_local_store::AppPaths::from_roots(
            dir.path().join("config"),
            dir.path().join("data"),
            dir.path().join("run"),
        );
        let services = services.with_profile_store(sqarvo_local_store::ProfileStore::new(&paths));

        #[cfg(unix)]
        let listener = LocalListener::bind_unix(&socket).expect("绑定 UDS");
        #[cfg(windows)]
        let listener = LocalListener::bind_tcp((std::net::Ipv4Addr::LOCALHOST, 0).into())
            .expect("绑定本机动态端口");
        #[cfg(windows)]
        let address = listener.tcp_addr().expect("读取实际端口");
        let (shutdown, receiver) = oneshot::channel();
        let handle = tokio::spawn(serve(listener, token.clone(), services, async move {
            let _ = receiver.await;
        }));

        Self {
            dir: Some(dir),
            #[cfg(unix)]
            socket,
            #[cfg(windows)]
            address,
            database,
            token,
            sessions,
            queries,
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

    #[cfg(windows)]
    async fn channel(&self) -> Channel {
        Endpoint::from_shared(format!("http://{}", self.address))
            .expect("回环端点")
            .connect_timeout(Duration::from_secs(5))
            .connect()
            .await
            .expect("连接回环 TCP")
    }

    #[cfg(unix)]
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

    /// 停止服务并验证清理：不再接受连接、临时目录（socket + 数据库）已删除。
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let joined = tokio::time::timeout(Duration::from_secs(10), self.handle)
            .await
            .expect("服务在超时前退出")
            .expect("服务任务未 panic");
        joined.expect("服务正常退出");
        // 同伴生进程的停机顺序一致。Windows 不能在 SQLite 仍持有文件时删除临时库。
        self.sessions.close_all().await;
        assert_eq!(self.sessions.active_count().await, 0);

        #[cfg(unix)]
        let closed = UnixStream::connect(&self.socket).await.is_err();
        #[cfg(windows)]
        let closed = tokio::net::TcpStream::connect(self.address).await.is_err();
        assert!(closed, "服务停止后不应再接受连接");

        let dir = self.dir.take().expect("临时目录只取一次");
        let root = dir.path().to_path_buf();
        assert!(root.join("e2e.db").exists(), "断开连接后数据库文件应仍在");
        dir.close().expect("释放临时数据库和运行时目录");
        assert!(!root.exists(), "临时目录（socket + 数据库）应被清理");
    }
}

fn auth(token: AuthToken) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone {
    move |mut request: Request<()>| {
        let value = token.expose().parse().expect("token 是合法 metadata");
        request.metadata_mut().insert(TOKEN_METADATA_KEY, value);
        Ok(request)
    }
}

/// 执行一个 RPC 并把失败定位到具体阶段。
fn stage<T>(name: &str, result: Result<tonic::Response<T>, Status>) -> T {
    match result {
        Ok(response) => response.into_inner(),
        Err(status) => panic!(
            "阶段「{name}」失败：{:?}（{}），error_code={:?}",
            status.code(),
            status.message(),
            status
                .metadata()
                .get("sqarvo-error-code")
                .and_then(|value| value.to_str().ok())
        ),
    }
}

fn int_at(row: &sqarvo_rpc_server::proto::common::v1::Row, index: usize) -> i64 {
    match row.values[index].value.as_ref() {
        Some(column_value::Value::Int64Value(value)) => *value,
        other => panic!("期望 INT64，实际 {other:?}"),
    }
}

fn text_at(row: &sqarvo_rpc_server::proto::common::v1::Row, index: usize) -> String {
    match row.values[index].value.as_ref() {
        Some(column_value::Value::TextValue(value)) => value.clone(),
        other => panic!("期望 TEXT，实际 {other:?}"),
    }
}

fn error_code_of(status: &Status) -> Option<&str> {
    status
        .metadata()
        .get("sqarvo-error-code")
        .and_then(|value| value.to_str().ok())
}

/// 主链路：Connect → Execute(CREATE/INSERT) → Execute(SELECT) → FetchBatch×2 →
/// Cancel → Close → Disconnect，并验证会话与查询登记归零。
#[tokio::test]
#[allow(clippy::too_many_lines)] // 端到端用例按阶段顺序串行验证，拆分会丢失链路顺序
async fn sqlite_lifecycle_over_local_ipc() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut anonymous = SystemServiceClient::new(channel.clone());
    let denied = anonymous
        .get_version(Empty {})
        .await
        .expect_err("未认证调用必须被拒绝");
    assert_eq!(denied.code(), Code::Unauthenticated);
    drop(anonymous);
    let mut system =
        SystemServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    // 阶段 1：协议版本。
    let version = stage("GetVersion", system.get_version(Empty {}).await);
    assert_eq!(version.protocol_version, PROTOCOL_VERSION);
    assert_eq!(version.service_version, sqarvo_common::BUILD_VERSION);

    // 阶段 2：连接临时 SQLite 库。
    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "e2e".to_owned(),
            })
            .await,
    );
    assert_eq!(connected.driver_id, "sqlite");
    assert_ne!(connected.session_id, "");
    assert_ne!(connected.connection_id, "");
    assert!(
        connected
            .capabilities
            .iter()
            .any(|name| name == "query_cancellation"),
        "SQLite 驱动应声明取消能力，实际 {:?}",
        connected.capabilities
    );
    assert!(
        connected
            .capabilities
            .iter()
            .any(|name| name == "transactions"),
        "SQLite 驱动已实现显式事务（#42），必须声明能力，实际 {:?}",
        connected.capabilities
    );
    let session_id = connected.session_id.clone();

    // 阶段 3：建表（无结果集，影响行数为 0）。
    let created = stage(
        "Execute(CREATE)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(created.statements.len(), 1);
    assert!(!created.statements[0].has_result_set);
    assert!(created.statements[0].result_meta.is_none());
    assert_eq!(created.statements[0].rows_affected, 0);
    assert_eq!(created.rows.len(), 0);
    assert!(!created.has_more);

    // 阶段 4：插入（影响行数 = 7）。
    let inserted = stage(
        "Execute(INSERT)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "INSERT INTO items(name) VALUES ('a'),('b'),('c'),('d'),('e'),('f'),('g')"
                    .to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(inserted.statements[0].rows_affected, 7);

    // 阶段 5：查询首批（每批 3 行）。
    let first = stage(
        "Execute(SELECT)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "SELECT id, name FROM items ORDER BY id".to_owned(),
                max_rows_per_batch: 3,
                timeout_millis: 5_000,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(first.statements[0].statement_index, 0, "v0.1 只有一条语句");
    let meta = first.statements[0]
        .result_meta
        .as_ref()
        .expect("SELECT 应返回列元数据");
    assert_eq!(meta.columns.len(), 2);
    assert_eq!(meta.columns[0].name, "id");
    assert_eq!(meta.columns[1].name, "name");
    assert_eq!(meta.columns[0].ordinal, 0);
    assert_eq!(meta.columns[1].ordinal, 1);
    assert_eq!(
        meta.columns[0].r#type.as_ref().expect("列类型").kind,
        2 // COLUMN_TYPE_INTEGER
    );
    assert_eq!(
        meta.columns[1].r#type.as_ref().expect("列类型").kind,
        5 // COLUMN_TYPE_TEXT
    );
    assert_eq!(
        meta.columns[1]
            .r#type
            .as_ref()
            .expect("列类型")
            .original_type_name,
        "TEXT"
    );
    assert_eq!(first.rows.len(), 3);
    assert!(first.has_more);
    assert_ne!(first.page_token, "");
    let query_id = first.query_id.clone();
    assert_ne!(query_id, "");

    // 阶段 6：额外拉取两批，拼回完整结果。
    let mut rows = first.rows.clone();
    let mut page_token = first.page_token.clone();
    let mut batches = 1;
    while !page_token.is_empty() {
        let next: FetchBatchResponse = stage(
            &format!("FetchBatch #{batches}"),
            queries
                .fetch_batch(FetchBatchRequest {
                    query_id: query_id.clone(),
                    page_token: page_token.clone(),
                    max_rows: 3,
                    statement_index: 0,
                })
                .await,
        );
        assert!(
            next.rows.len() <= 3,
            "批次不得超请求行数：{}",
            next.rows.len()
        );
        rows.extend(next.rows);
        page_token = next.page_token;
        batches += 1;
        assert!(batches <= 10, "分批未收敛");
    }
    assert_eq!(batches, 3, "7 行按每批 3 行应分成 3 批");
    assert_eq!(
        rows.iter().map(|row| int_at(row, 0)).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6, 7]
    );
    assert_eq!(
        rows.iter().map(|row| text_at(row, 1)).collect::<Vec<_>>(),
        vec!["a", "b", "c", "d", "e", "f", "g"]
    );

    // 阶段 7：取消已读完的查询必须幂等（不报错、不崩溃）。
    for attempt in 1..=2 {
        stage(
            &format!("Cancel #{attempt}"),
            queries
                .cancel(CancelQueryRequest {
                    query_id: query_id.clone(),
                })
                .await,
        );
    }

    // 阶段 8：关闭查询；之后再用旧 token 拉取必须 NotFound。
    stage(
        "Close",
        queries
            .close(CloseQueryRequest {
                query_id: query_id.clone(),
            })
            .await,
    );
    let after_close = queries
        .fetch_batch(FetchBatchRequest {
            query_id: query_id.clone(),
            page_token: "3".to_owned(),
            max_rows: 3,
            statement_index: 0,
        })
        .await
        .expect_err("关闭后不可再拉取");
    assert_eq!(after_close.code(), Code::NotFound);
    assert_eq!(
        error_code_of(&after_close),
        Some(ErrorCode::QUERY_NOT_FOUND.as_str())
    );

    // 阶段 9：断开连接，会话与查询登记必须归零。
    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    assert_eq!(server.sessions.active_count().await, 0, "会话未释放");
    assert_eq!(server.queries.active(), 0, "查询登记未清空");

    // 断连后同一 session_id 不可再执行。
    let after_disconnect = queries
        .execute(ExecuteQueryRequest {
            session_id,
            sql: "SELECT 1".to_owned(),
            ..ExecuteQueryRequest::default()
        })
        .await
        .expect_err("会话已断开");
    assert_eq!(after_disconnect.code(), Code::NotFound);

    server.stop().await;
}

// 这两个测试在 Execute 返回后只派发一次 Fetch。该会话的执行锁被占用
// 才说明 Fetch 已抵达服务端，不能用任务尚未返回或固定延迟代替。
async fn wait_for_fetch(server: &E2eServer, session: &str) {
    use futures_util::FutureExt;

    let id = session.parse().expect("会话标识");
    let handle = server.sessions.acquire(&id).await.expect("获取测试会话");
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            // 单次轮询禁用 Tokio 的协作预算，避免因预算耗尽误判锁竞争。
            match tokio::task::unconstrained(handle.lock_query()).now_or_never() {
                None => break,
                Some(Ok(guard)) => drop(guard),
                Some(Err(_)) => panic!("会话已关闭"),
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Fetch 未进入服务端执行锁");
}

/// 验证独立 C++ 客户端与真实 Rust 服务互通。仅显式运行，令牌只经子进程的匿名管道传递。
#[cfg(windows)]
#[tokio::test]
#[ignore = "requires SQARVO_RPC_SMOKE_EXE pointing to the freshly built Windows C++ client"]
async fn windows_cpp_sqlite_client() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let executable = PathBuf::from(std::env::var_os("SQARVO_RPC_SMOKE_EXE").expect("客户端路径"));
    assert!(executable.is_absolute() && executable.is_file());
    let server = E2eServer::start();
    let mut child = tokio::process::Command::new(executable)
        .arg(&server.database)
        .current_dir(server.dir.as_ref().expect("临时目录").path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("启动原生客户端");
    let mut input = child.stdin.take().expect("匿名管道");
    input
        .write_all(format!("{}\n", server.address.port()).as_bytes())
        .await
        .expect("传递回环端口");
    input
        .write_all(server.token.expose().as_bytes())
        .await
        .expect("传递测试服务令牌");
    input.write_all(b"\n").await.expect("结束握手");
    let output = child.stdout.take().expect("测试同步管道");
    let mut lines = BufReader::new(output.take(8192)).lines();
    let mut observed = 0;
    let mut complete = false;
    let status = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = lines.next_line().await.expect("读取测试状态") {
            if let Some(session) = line.strip_prefix("FETCH ") {
                wait_for_fetch(&server, session).await;
                input.write_all(b"READY\n").await.expect("应答在途拉取");
                observed += 1;
            } else if line == "SMOKE_RESULT ok=1" {
                complete = true;
            }
        }
        child.wait().await.expect("等待原生客户端")
    })
    .await
    .expect("原生客户端超时");
    assert!(status.success(), "客户端返回 {status}");
    assert_eq!(observed, 2, "显式取消和 stop_token 都要验证在途拉取");
    assert!(complete, "未收到客户端完成标记");
    assert_eq!(server.sessions.active_count().await, 0, "会话未释放");
    assert_eq!(server.queries.active(), 0, "查询登记未清空");
    server.stop().await;
    println!("SMOKE_RESULT ok=1");
}

/// 慢查询在执行中被 `Cancel` 中断，2 秒内生效且登记被回收。
#[tokio::test]
#[allow(clippy::too_many_lines)] // 连接→慢查询→取消→关闭→恢复→断连是一条不可拆分的链路
async fn cancel_interrupts_running_fetch_within_deadline() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let mut canceller = queries.clone();

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "cancel".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();

    // 每行都要跑一次与行号相关的递归子查询：单行很快，整批需要数秒，
    // 从而使「拉取进行中」这一状态稳定可测。
    let slow_sql = "SELECT i, (SELECT sum(x) FROM (WITH RECURSIVE c(x) AS \
         (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2000 + i) SELECT x FROM c)) AS total \
         FROM (WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 5000) \
         SELECT i FROM r)";
    let first: ExecuteQueryResponse = stage(
        "Execute(slow)",
        queries
            .clone()
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: slow_sql.to_owned(),
                max_rows_per_batch: 1,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(first.rows.len(), 1);
    assert!(first.has_more, "慢查询应还有后续批次");
    let query_id = first.query_id.clone();
    let page_token = first.page_token.clone();

    // 拉取大量行：它会在驱动线程里持续数秒。
    let mut fetcher = queries.clone();
    let fetching = tokio::spawn(async move {
        fetcher
            .fetch_batch(FetchBatchRequest {
                query_id,
                page_token,
                max_rows: 5_000,
                statement_index: 0,
            })
            .await
    });

    wait_for_fetch(&server, &session_id).await;

    let started = Instant::now();
    stage(
        "Cancel",
        canceller
            .cancel(CancelQueryRequest {
                query_id: first.query_id.clone(),
            })
            .await,
    );
    // 重复取消保持成功（幂等）。
    stage(
        "Cancel(again)",
        canceller
            .cancel(CancelQueryRequest {
                query_id: first.query_id.clone(),
            })
            .await,
    );

    let interrupted = fetching
        .await
        .expect("拉取任务未 panic")
        .expect_err("取消后拉取应失败");
    let elapsed = started.elapsed();
    assert_eq!(interrupted.code(), Code::Cancelled);
    assert_eq!(
        error_code_of(&interrupted),
        Some(ErrorCode::QUERY_CANCELLED.as_str())
    );
    assert!(
        elapsed < CANCEL_DEADLINE,
        "取消应在 {CANCEL_DEADLINE:?} 内生效，实际 {elapsed:?}"
    );

    // 取消后必须能关闭并释放登记，否则并发名额会泄漏。
    stage(
        "Close(after cancel)",
        canceller
            .close(CloseQueryRequest {
                query_id: first.query_id.clone(),
            })
            .await,
    );
    assert_eq!(server.queries.active(), 0, "取消的查询登记未回收");

    // 会话应恢复空闲，可继续执行新查询。
    let recovered = stage(
        "Execute(recover)",
        queries
            .clone()
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "SELECT 1".to_owned(),
                timeout_millis: 5_000,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(recovered.rows.len(), 1);

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    assert_eq!(server.sessions.active_count().await, 0);
    assert_eq!(server.queries.active(), 0);

    server.stop().await;
}

/// 服务端把超过上限的批次行数压到 `QueryLimits::max_batch_rows`。
#[tokio::test]
async fn server_clamps_batch_rows_to_limit() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "clamp".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();

    stage(
        "Execute(CREATE)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "CREATE TABLE t(v INTEGER)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    stage(
        "Execute(INSERT 6000)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 6000) \
                      INSERT INTO t(v) SELECT x FROM c"
                    .to_owned(),
                timeout_millis: 30_000,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );

    let max_batch_rows =
        usize::try_from(server.queries.limits().max_batch_rows).expect("批次上限应适合 usize");
    let first = stage(
        "Execute(SELECT huge batch)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "SELECT v FROM t ORDER BY v".to_owned(),
                // 远超上限的请求必须被压缩，而不是照单返回。
                max_rows_per_batch: 100_000,
                timeout_millis: 30_000,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(first.rows.len(), max_batch_rows, "首批应被压到上限");
    assert!(first.has_more);

    let rest: FetchBatchResponse = stage(
        "FetchBatch(rest)",
        queries
            .fetch_batch(FetchBatchRequest {
                query_id: first.query_id.clone(),
                page_token: first.page_token.clone(),
                max_rows: 100_000,
                statement_index: 0,
            })
            .await,
    );
    assert_eq!(rest.rows.len(), 6_000 - max_batch_rows);
    assert!(!rest.has_more);
    assert!(rest.complete);

    // 首批 + 后续批必须完整且不重复。
    let mut ids: Vec<i64> = first.rows.iter().map(|row| int_at(row, 0)).collect();
    ids.extend(rest.rows.iter().map(|row| int_at(row, 0)));
    assert_eq!(ids, (1..=6_000).collect::<Vec<i64>>());

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    assert_eq!(server.sessions.active_count().await, 0);
    assert_eq!(server.queries.active(), 0);

    server.stop().await;
}

/// ADR 0030：`ConnectionService.GetSessionContext` 走真实链路。
///
/// 三条断言：
///
/// 1. 会话的就绪上下文是服务端真值（SQLite 恒为 `main`）与层级类型（`DATABASE`）；
/// 2. 未知会话报 `session.not_found`，不是「返回空库名」；
/// 3. 驱动未声明 `session_catalog_switch`（SQLite）时，`Execute.catalog` 非空必须以
///    `UNIMPLEMENTED` + `capability.unsupported` 拒绝——**不得静默忽略**。
#[tokio::test]
async fn session_context_is_readable_and_catalog_switch_is_explicitly_unsupported() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "ctx".to_owned(),
            })
            .await,
    );
    assert!(
        connected
            .capabilities
            .iter()
            .any(|name| name == "session_context"),
        "SQLite 必须声明库上下文能力，实际 {:?}",
        connected.capabilities
    );
    assert!(
        !connected
            .capabilities
            .iter()
            .any(|name| name == "session_catalog_switch"),
        "SQLite 没有切库概念，不得声明该能力"
    );
    let session_id = connected.session_id.clone();

    let context = stage(
        "GetSessionContext",
        connections
            .get_session_context(GetSessionContextRequest {
                session_id: session_id.clone(),
            })
            .await,
    );
    assert_eq!(context.session_id, session_id);
    assert_eq!(context.driver_id, "sqlite");
    assert_eq!(context.default_catalog, "main");
    assert_eq!(context.catalog_kind, CatalogKind::Database as i32);
    assert_eq!(context.sql_mode, None, "SQLite has no mutable SQL mode");
    assert_eq!(context.transaction_open, Some(false));

    for (sql, expected) in [("BEGIN", true), ("ROLLBACK", false)] {
        stage(
            sql,
            queries
                .execute(ExecuteQueryRequest {
                    session_id: session_id.clone(),
                    sql: sql.to_owned(),
                    ..ExecuteQueryRequest::default()
                })
                .await,
        );
        let context = stage(
            "raw SQL transaction context",
            connections
                .get_session_context(GetSessionContextRequest {
                    session_id: session_id.clone(),
                })
                .await,
        );
        assert_eq!(context.transaction_open, Some(expected));
    }

    // 未知会话：明确 NOT_FOUND + 稳定错误码，而不是「空库名」。
    let unknown = connections
        .get_session_context(GetSessionContextRequest {
            session_id: sqarvo_common::SessionId::new().to_string(),
        })
        .await
        .expect_err("未知会话必须失败");
    assert_eq!(unknown.code(), Code::NotFound);
    assert_eq!(error_code_of(&unknown), Some("session.not_found"));

    // 非空 catalog 在不支持切库的驱动上必须显式拒绝。
    let unsupported = queries
        .execute(ExecuteQueryRequest {
            session_id: session_id.clone(),
            sql: "SELECT 1".to_owned(),
            catalog: "main".to_owned(),
            ..ExecuteQueryRequest::default()
        })
        .await
        .expect_err("SQLite 不支持切库，必须显式拒绝");
    assert_eq!(unsupported.code(), Code::Unimplemented);
    assert_eq!(error_code_of(&unsupported), Some("capability.unsupported"));

    // 空 catalog 完全等于旧行为：同一条 SQL 还能正常执行。
    let ok = stage(
        "Execute(no catalog)",
        queries
            .execute(ExecuteQueryRequest {
                session_id,
                sql: "SELECT 1".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(ok.rows.len(), 1);
}

/// ADR 0030：`ConnectionService.SetSessionContext` 是切库的**另一个入口**，不是第二套语义。
///
/// 三条断言：
///
/// 1. 非空 `catalog` 在未声明 `session_catalog_switch` 的驱动（SQLite）上必须以
///    `UNIMPLEMENTED` + `capability.unsupported` 拒绝——与 `Execute.catalog` 同一条错误；
/// 2. 未知会话 → `NOT_FOUND` + `session.not_found`，与 `GetSessionContext` 相同；
/// 3. 空 `catalog` = 不改变会话当前库：成功返回当前上下文（`main`），且**不做切库能力检查**
///    ——这条路径用不到切库能力，否则 SQLite 上「只想读上下文」也会被无端拒绝。
#[tokio::test]
async fn set_session_context_shares_catalog_switch_semantics() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "set-ctx".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id;

    // 非空 catalog：与 Execute.catalog 同一条拒绝（不支持就明说，不静默忽略）。
    let unsupported = connections
        .set_session_context(SetSessionContextRequest {
            session_id: session_id.clone(),
            catalog: "main".to_owned(),
        })
        .await
        .expect_err("SQLite 不支持切库，SetSessionContext 也必须显式拒绝");
    assert_eq!(unsupported.code(), Code::Unimplemented);
    assert_eq!(error_code_of(&unsupported), Some("capability.unsupported"));

    // 未知会话：与 GetSessionContext 同一条错误码。
    let unknown = connections
        .set_session_context(SetSessionContextRequest {
            session_id: sqarvo_common::SessionId::new().to_string(),
            catalog: "main".to_owned(),
        })
        .await
        .expect_err("未知会话必须失败");
    assert_eq!(unknown.code(), Code::NotFound);
    assert_eq!(error_code_of(&unknown), Some("session.not_found"));

    // 空 catalog：不改动，成功返回当前上下文（客户端不必再问一次 GetSessionContext）。
    let unchanged = stage(
        "SetSessionContext(empty)",
        connections
            .set_session_context(SetSessionContextRequest {
                session_id: session_id.clone(),
                catalog: String::new(),
            })
            .await,
    );
    assert_eq!(unchanged.session_id, session_id);
    assert_eq!(unchanged.driver_id, "sqlite");
    assert_eq!(unchanged.default_catalog, "main");
    assert_eq!(unchanged.catalog_kind, CatalogKind::Database as i32);

    server.stop().await;
}

/// #187：多语句脚本经 gRPC 的全链路——能力位、全量摘要、逐语句分批 fetch、
/// `complete` 的查询级语义（某个结果集读完不等于查询结束）、读完即释放。
#[tokio::test]
#[allow(clippy::too_many_lines)] // 连接→脚本→逐语句取数→释放→断连是一条不可拆分的链路
async fn multi_statement_script_over_local_ipc() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "multi".to_owned(),
            })
            .await,
    );
    assert!(
        connected
            .capabilities
            .iter()
            .any(|name| name == "multiple_statements"),
        "SQLite 应经 Capabilities::names() 声明多语句能力，实际 {:?}",
        connected.capabilities
    );
    let session_id = connected.session_id.clone();

    stage(
        "Execute(CREATE)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "CREATE TABLE t(v INTEGER)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    stage(
        "Execute(INSERT)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "INSERT INTO t(v) VALUES (1),(2),(3),(4),(5)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );

    // 三条脚本：SELECT / UPDATE / SELECT，每批 2 行。
    let start = stage(
        "Execute(script)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "SELECT v FROM t ORDER BY v; UPDATE t SET v = v + 10; \
                      SELECT v FROM t ORDER BY v"
                    .to_owned(),
                max_rows_per_batch: 2,
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(start.statements.len(), 3, "statements[] 应返回全量摘要");
    for (index, statement) in start.statements.iter().enumerate() {
        assert_eq!(statement.statement_index, u32::try_from(index).unwrap());
        assert_ne!(statement.sql_preview.trim(), "");
    }
    assert!(start.statements[0].has_result_set);
    assert!(start.statements[0].result_meta.is_some());
    assert!(!start.statements[1].has_result_set);
    assert_eq!(start.statements[1].rows_affected, 5);
    assert!(start.statements[2].has_result_set);
    assert_eq!(start.rows.len(), 2);
    assert_eq!(int_at(&start.rows[0], 0), 1);
    assert_eq!(int_at(&start.rows[1], 0), 2);
    assert!(start.has_more);
    assert_eq!(start.page_token, "2");
    let query_id = start.query_id.clone();

    // 第一个结果集续拉至读完：complete 仍为 false（还有语句未读）。
    let batch = stage(
        "FetchBatch(stmt0 #2)",
        queries
            .fetch_batch(FetchBatchRequest {
                query_id: query_id.clone(),
                page_token: "2".to_owned(),
                max_rows: 2,
                statement_index: 0,
            })
            .await,
    );
    assert_eq!(batch.rows.len(), 2);
    assert_eq!(int_at(&batch.rows[0], 0), 3);
    assert!(batch.has_more);
    assert!(!batch.complete, "单语句读完不等于查询结束");
    let batch = stage(
        "FetchBatch(stmt0 #3)",
        queries
            .fetch_batch(FetchBatchRequest {
                query_id: query_id.clone(),
                page_token: batch.page_token,
                max_rows: 2,
                statement_index: 0,
            })
            .await,
    );
    assert_eq!(batch.rows.len(), 1);
    assert_eq!(int_at(&batch.rows[0], 0), 5);
    assert!(!batch.has_more);
    assert!(!batch.complete, "stmt1/stmt2 尚未读取，查询未结束");

    // 写语句的 fetch：空批、has_more=false、complete=false。
    let batch = stage(
        "FetchBatch(stmt1 write)",
        queries
            .fetch_batch(FetchBatchRequest {
                query_id: query_id.clone(),
                page_token: String::new(),
                max_rows: 2,
                statement_index: 1,
            })
            .await,
    );
    assert_eq!(batch.rows.len(), 0);
    assert!(!batch.has_more);
    assert!(!batch.complete);

    // 第三个结果集：UPDATE 副作用可见（11..15），最后一批 complete=true。
    let mut page_token = String::new();
    let mut values = Vec::new();
    let mut complete = false;
    for _ in 0..5 {
        let batch = stage(
            "FetchBatch(stmt2)",
            queries
                .fetch_batch(FetchBatchRequest {
                    query_id: query_id.clone(),
                    page_token: page_token.clone(),
                    max_rows: 2,
                    statement_index: 2,
                })
                .await,
        );
        values.extend(batch.rows.iter().map(|row| int_at(row, 0)));
        page_token = batch.page_token;
        complete = batch.complete;
        if !batch.has_more {
            break;
        }
        assert!(!batch.complete);
    }
    assert_eq!(values, vec![11, 12, 13, 14, 15]);
    assert!(complete, "全部结果集读完后 complete 必须为 true");

    // 缓冲已释放：再拉取 NotFound，登记已回收。
    let after = queries
        .fetch_batch(FetchBatchRequest {
            query_id: query_id.clone(),
            page_token: String::new(),
            max_rows: 2,
            statement_index: 2,
        })
        .await
        .expect_err("读完后查询应已释放");
    assert_eq!(after.code(), Code::NotFound);
    assert_eq!(
        error_code_of(&after),
        Some(ErrorCode::QUERY_NOT_FOUND.as_str())
    );
    stage(
        "Close",
        queries
            .close(CloseQueryRequest {
                query_id: query_id.clone(),
            })
            .await,
    );

    // Empty secondary results still need one FetchBatch acknowledgement.
    let empty = stage(
        "Execute(script with empty secondary results)",
        queries
            .execute(ExecuteQueryRequest {
                session_id,
                sql: "SELECT 1; SELECT v FROM t WHERE 0; SELECT v FROM t WHERE 0".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert!(!empty.has_more);
    assert_eq!(empty.statements.len(), 3);
    for (statement_index, complete) in [(2, false), (1, true)] {
        let batch = stage(
            "FetchBatch(empty)",
            queries
                .fetch_batch(FetchBatchRequest {
                    query_id: empty.query_id.clone(),
                    statement_index,
                    ..FetchBatchRequest::default()
                })
                .await,
        );
        assert_eq!(batch.rows, []);
        assert!(!batch.has_more);
        assert_eq!(batch.complete, complete);
    }
    assert_eq!(server.queries.active(), 0);

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    assert_eq!(server.sessions.active_count().await, 0);
    assert_eq!(server.queries.active(), 0, "查询登记未清空");
    server.stop().await;
}

/// #187：脚本第 2 条失败经 gRPC 的 trailing metadata——
/// `sqarvo-failed-statement=1`、`sqarvo-completed-statements=1`，
/// 错误分类保留驱动原样；第 1 条副作用保留、第 3 条不执行；
/// 普通单语句错误不得携带这两个键。
#[tokio::test]
#[allow(clippy::too_many_lines)] // 失败定位→副作用核对→恢复是一条完整验收链路
async fn script_failure_position_metadata_over_local_ipc() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "script-failure".to_owned(),
            })
            .await,
    );
    let session_id = connected.session_id.clone();
    stage(
        "Execute(CREATE+INSERT)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "CREATE TABLE t(x INTEGER); INSERT INTO t(x) VALUES (0)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );

    let failed = queries
        .execute(ExecuteQueryRequest {
            session_id: session_id.clone(),
            sql: "UPDATE t SET x = x + 1; SELECT * FROM missing_table_187; \
                  UPDATE t SET x = x + 100"
                .to_owned(),
            ..ExecuteQueryRequest::default()
        })
        .await
        .expect_err("第 2 条应失败");
    // 分类保留驱动 classify 原样（IO → Internal），不强制改码。
    assert_eq!(failed.code(), Code::Internal);
    assert_eq!(error_code_of(&failed), Some(ErrorCode::IO.as_str()));
    assert_eq!(
        failed
            .metadata()
            .get("sqarvo-failed-statement")
            .and_then(|value| value.to_str().ok()),
        Some("1"),
        "失败语句序号（0 起始）必须经 trailing metadata 过网"
    );
    assert_eq!(
        failed
            .metadata()
            .get("sqarvo-completed-statements")
            .and_then(|value| value.to_str().ok()),
        Some("1"),
        "已完成语句数必须经 trailing metadata 过网"
    );
    // 失败查询不得残留在登记表。
    assert_eq!(server.queries.active(), 0, "失败脚本应已回收登记");

    // 不隐式回滚：第 1 条 +1 保留；第 3 条 +100 未执行。
    let probe = stage(
        "Execute(probe)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: session_id.clone(),
                sql: "SELECT x FROM t".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(int_at(&probe.rows[0], 0), 1);
    stage(
        "Close(probe)",
        queries
            .close(CloseQueryRequest {
                query_id: probe.query_id,
            })
            .await,
    );

    // 普通单语句错误：不得携带失败位置 metadata（旧客户端行为不变）。
    let plain = queries
        .execute(ExecuteQueryRequest {
            session_id: session_id.clone(),
            sql: "SELEC 1".to_owned(),
            ..ExecuteQueryRequest::default()
        })
        .await
        .expect_err("语法错误应失败");
    assert!(plain.metadata().get("sqarvo-failed-statement").is_none());
    assert!(
        plain
            .metadata()
            .get("sqarvo-completed-statements")
            .is_none()
    );

    stage(
        "Disconnect",
        connections
            .disconnect(DisconnectRequest {
                connection_id: connected.connection_id.clone(),
            })
            .await,
    );
    assert_eq!(server.queries.active(), 0);
    server.stop().await;
}

/// #187：脚本缓冲超预算经 gRPC——`ResourceExhausted` + `query.script_too_large` +
/// 失败位置 metadata；文案建议拆分脚本或加 LIMIT。
#[tokio::test]
async fn script_row_budget_metadata_over_local_ipc() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "script-budget".to_owned(),
            })
            .await,
    );
    let failed = queries
        .execute(ExecuteQueryRequest {
            session_id: connected.session_id.clone(),
            sql: "SELECT 1; WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL \
                  SELECT x+1 FROM c WHERE x<150000) SELECT x FROM c"
                .to_owned(),
            ..ExecuteQueryRequest::default()
        })
        .await
        .expect_err("150001 行应超预算");
    assert_eq!(failed.code(), Code::ResourceExhausted);
    assert_eq!(
        error_code_of(&failed),
        Some(ErrorCode::QUERY_SCRIPT_TOO_LARGE.as_str())
    );
    assert!(failed.message().contains("LIMIT"));
    assert_eq!(
        failed
            .metadata()
            .get("sqarvo-failed-statement")
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        failed
            .metadata()
            .get("sqarvo-completed-statements")
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );
    assert_eq!(server.queries.active(), 0, "超预算脚本应已回收登记");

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

/// #238：多语句脚本的逐语句耗时（前端「消息」页 `Query Time` 的真值来源）。
///
/// 断言不是「有个非零数」就算过。脚本里刻意放了两种量级的语句——20k 行写入与
/// 20k 行聚合 vs 1 行写入与 `SELECT 1`——若耗时是常量、整段均摊或按语句数平均，
/// 「重的必须明显慢于轻的」这一条就不可能满足；再叠上「逐条之和不超过整次
/// Execute 的墙钟」，把每条语句各自独立计时这条要求钉死。
#[tokio::test]
#[allow(clippy::too_many_lines)] // 连接→脚本→逐条耗时→释放→断连是一条验收链路
async fn statement_elapsed_millis_is_measured_per_statement() {
    let server = E2eServer::start();
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));

    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(server.params()),
                display_name: "statement-timing".to_owned(),
            })
            .await,
    );
    stage(
        "Execute(CREATE)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: connected.session_id.clone(),
                sql: "CREATE TABLE t(v INTEGER)".to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );

    // 2×INSERT（20k 行 / 1 行）+ 2×SELECT（20k 行聚合 / 常量）。
    let script = "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < 20000) \
                  INSERT INTO t(v) SELECT x FROM seq; \
                  INSERT INTO t(v) VALUES (0); \
                  SELECT count(*), sum(v) FROM t; \
                  SELECT 1";

    let wall_started = Instant::now();
    let start = stage(
        "Execute(script)",
        queries
            .execute(ExecuteQueryRequest {
                session_id: connected.session_id.clone(),
                sql: script.to_owned(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    let wall = wall_started.elapsed();

    assert_eq!(start.statements.len(), 4, "statements[] 应返回全量摘要");
    let elapsed: Vec<u64> = start
        .statements
        .iter()
        .map(|statement| statement.elapsed_millis)
        .collect();
    println!(
        "逐语句 elapsed_millis = {elapsed:?}，整次 Execute 墙钟 = {} ms",
        wall.as_millis()
    );

    for (index, millis) in elapsed.iter().enumerate() {
        assert!(
            *millis > 0,
            "第 {index} 条语句应有真实测量值（0 只表示「未测量」），实际 {elapsed:?}"
        );
    }

    // 逐条分别计时：20k 行写入与 20k 行聚合必须明显慢于 1 行写入与 SELECT 1。
    let heavy = elapsed[0].max(elapsed[2]);
    let light = elapsed[1].max(elapsed[3]);
    assert!(
        heavy > light,
        "重语句（{heavy} ms）必须慢于轻语句（{light} ms）：相等即意味着耗时是常量或均摊，\
         不是分别测量的。实际 {elapsed:?}"
    );

    // 逐条之和不超过整次 Execute 的墙钟（2ms 容差留给每条的 >=1ms 下限取整与调度抖动）。
    let total: u64 = elapsed.iter().sum();
    let wall_millis = u64::try_from(wall.as_millis()).unwrap_or(u64::MAX);
    assert!(
        total <= wall_millis + 2,
        "逐条之和 {total} ms 不应超过整次 Execute 的墙钟 {wall_millis} ms（{elapsed:?}）"
    );

    // 只验耗时，不消费结果集：直接 Close 释放查询登记。
    let query_id = start.query_id.clone();
    stage(
        "Close",
        queries
            .close(CloseQueryRequest {
                query_id: query_id.clone(),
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
    assert_eq!(server.sessions.active_count().await, 0);
    assert_eq!(server.queries.active(), 0, "查询登记未清空");
    server.stop().await;
}

async fn save_script_profile(server: &E2eServer) -> ConnectionProfile {
    let channel = server.channel().await;
    let mut profiles =
        ConnectionProfileServiceClient::with_interceptor(channel, auth(server.token.clone()));
    stage(
        "SaveProfile",
        profiles
            .save_profile(SaveProfileRequest {
                profile: Some(ConnectionProfile {
                    name: "script fixture".into(),
                    params: Some(server.params()),
                    ..ConnectionProfile::default()
                }),
                ..SaveProfileRequest::default()
            })
            .await,
    )
}

#[tokio::test]
async fn queued_script_cannot_dispatch_after_profile_revision_changes() {
    let server = E2eServer::start();
    let profile = save_script_profile(&server).await;
    let channel = server.channel().await;
    let mut profiles = ConnectionProfileServiceClient::with_interceptor(
        channel.clone(),
        auth(server.token.clone()),
    );
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Connect old target",
        connections
            .connect(ConnectRequest {
                params: profile.params.clone(),
                ..ConnectRequest::default()
            })
            .await,
    );
    let handle = server
        .sessions
        .acquire(&connected.session_id.parse().unwrap())
        .await
        .unwrap();
    let lease = handle.lock_query().await.unwrap();
    let mut script_client = queries.clone();
    let session_id = connected.session_id.clone();
    let profile_id = profile.profile_id.clone();
    let revision = profile.revision;
    let script = tokio::spawn(async move {
        script_client
            .execute_script(ExecuteScriptRequest {
                session_id,
                sql: "CREATE TABLE must_not_exist(id INTEGER);".into(),
                catalog: "main".into(),
                profile_id,
                profile_revision: revision,
            })
            .await
    });
    tokio::time::timeout(CANCEL_DEADLINE, async {
        while server.queries.active() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("script registered and waiting for the real session lease");

    let mut revised = profile;
    revised.params.as_mut().unwrap().host = server
        .database
        .with_file_name("replacement.db")
        .display()
        .to_string();
    revised
        .file_path
        .clone_from(&revised.params.as_ref().unwrap().host);
    let saved = stage(
        "SaveProfile while SQL is queued",
        profiles
            .save_profile(SaveProfileRequest {
                profile: Some(revised),
                expected_revision: Some(revision),
                ..SaveProfileRequest::default()
            })
            .await,
    );
    assert!(saved.revision > revision);
    drop(lease);
    let failure = script.await.unwrap().unwrap_err();
    assert_eq!(failure.code(), Code::FailedPrecondition);
    assert_eq!(
        failure.metadata().get("sqarvo-error-code").unwrap(),
        "profile.revision_conflict"
    );
    let readback = stage(
        "Read old physical target",
        queries
            .execute(ExecuteQueryRequest {
                session_id: connected.session_id,
                sql: "SELECT name FROM sqlite_schema WHERE name='must_not_exist'".into(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    );
    assert_eq!(readback.rows, Vec::new());
    assert!(!server.database.with_file_name("replacement.db").exists());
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

#[tokio::test]
async fn file_execution_settles_without_rows_or_cursor() {
    let server = E2eServer::start();
    let profile = save_script_profile(&server).await;
    let mut desktop_params = profile.params.clone().unwrap();
    assert!(!desktop_params.properties.contains_key("read_only"));
    // The desktop materializes SQLite's writable default when opening a tab.
    desktop_params
        .properties
        .insert("read_only".into(), "false".into());
    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut queries = QueryServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connected = stage(
        "Connect",
        connections
            .connect(ConnectRequest {
                params: Some(desktop_params),
                ..ConnectRequest::default()
            })
            .await,
    );
    let request = |sql: String| ExecuteScriptRequest {
        session_id: connected.session_id.clone(),
        sql,
        catalog: "main".into(),
        profile_id: profile.profile_id.clone(),
        profile_revision: profile.revision,
    };
    let oversized = queries
        .execute_script(request(" ".repeat(1024 * 1024 + 1)))
        .await;
    assert_eq!(oversized.unwrap_err().code(), Code::InvalidArgument);
    let query = "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<768) SELECT hex(zeroblob(32768)) FROM seq;";
    let result = stage("ExecuteScript", queries.execute_script(request(format!(
        "CREATE TABLE proof(id INTEGER); {query} {query} BEGIN; INSERT INTO proof VALUES (1); ROLLBACK;
        BEGIN; INSERT INTO proof VALUES (2); COMMIT;"
    ))).await);
    assert_ne!(result.query_id, "");
    assert!(result.statements.is_empty() && result.rows.is_empty());
    assert!(result.page_token.is_empty() && !result.has_more && result.edit_target.is_none());
    let failure = queries.execute_script(request(
        "INSERT INTO proof VALUES (3); INSERT INTO missing VALUES (4); INSERT INTO proof VALUES (5);".into()
    )).await.unwrap_err();
    assert_eq!(
        failure
            .metadata()
            .get("sqarvo-completed-statements")
            .unwrap(),
        "1"
    );
    let rows = stage(
        "Execute verification",
        queries
            .execute(ExecuteQueryRequest {
                session_id: connected.session_id.clone(),
                sql: "SELECT id FROM proof ORDER BY id".into(),
                ..ExecuteQueryRequest::default()
            })
            .await,
    )
    .rows;
    assert_eq!(
        rows.iter().map(|row| int_at(row, 0)).collect::<Vec<_>>(),
        [2, 3]
    );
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

#[tokio::test]
#[allow(clippy::too_many_lines)] // One physical database and session are observed across the checks.
async fn sqlite_whole_table_action_over_local_ipc() {
    use sqarvo_rpc_server::proto::services::v1::{
        BeginTransactionRequest, ExecuteTableActionRequest, ObjectKind, ObjectRef, TableAction,
        TransactionRef, table_data_service_client::TableDataServiceClient,
        transaction_service_client::TransactionServiceClient,
    };

    let server = E2eServer::start();
    let observer = rusqlite::Connection::open(&server.database).unwrap();
    observer
        .execute_batch(
            r#"CREATE TABLE "a.b" (id INTEGER PRIMARY KEY AUTOINCREMENT);
           CREATE TABLE audit (id INTEGER);
           CREATE TRIGGER log_delete AFTER DELETE ON "a.b"
               BEGIN INSERT INTO audit VALUES (old.id); END;
           CREATE TABLE refusing (id INTEGER PRIMARY KEY);
           CREATE TRIGGER refuse_delete BEFORE DELETE ON refusing
               WHEN old.id = 2 BEGIN SELECT RAISE(IGNORE); END;
           INSERT INTO refusing VALUES (1), (2);
           CREATE VIEW fake_table AS SELECT * FROM "a.b";
           CREATE TABLE parent (id INTEGER PRIMARY KEY);
           CREATE TABLE child (parent_id REFERENCES parent(id));
           INSERT INTO parent VALUES (1);
           INSERT INTO child VALUES (1);
           INSERT INTO "a.b" DEFAULT VALUES;"#,
        )
        .unwrap();

    let channel = server.channel().await;
    let mut connections =
        ConnectionServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut data =
        TableDataServiceClient::with_interceptor(channel.clone(), auth(server.token.clone()));
    let mut transaction =
        TransactionServiceClient::with_interceptor(channel, auth(server.token.clone()));
    let connect = |params| ConnectRequest {
        params: Some(params),
        ..Default::default()
    };
    let session = stage(
        "connect",
        connections.connect(connect(server.params())).await,
    )
    .session_id;
    let checked_request = |session_id: &str, name: &str| ExecuteTableActionRequest {
        object: Some(ObjectRef {
            session_id: session_id.to_owned(),
            catalog: "main".to_owned(),
            name: name.to_owned(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        }),
        action: TableAction::Empty as i32,
        acknowledge_risk: true,
        ..Default::default()
    };
    let request = checked_request(&session, "a.b");
    let count = |sql: &str| observer.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    let cases = [
        (
            ExecuteTableActionRequest {
                acknowledge_risk: false,
                ..request.clone()
            },
            "table_data.confirmation_required",
        ),
        (
            ExecuteTableActionRequest {
                action: TableAction::Truncate as i32,
                ..request.clone()
            },
            "capability.unsupported",
        ),
        (
            checked_request(&session, "fake_table"),
            "sqlite.object_not_found",
        ),
        (
            checked_request(&session, "refusing"),
            "table_data.rows_remain",
        ),
    ];
    for (request, expected) in cases {
        let rejected = data.execute_table_action(request).await.unwrap_err();
        assert_eq!(error_code_of(&rejected), Some(expected));
    }
    assert_eq!(count("SELECT count(*) FROM refusing"), 2);
    assert!(
        data.execute_table_action(checked_request(&session, "parent"))
            .await
            .is_err()
    );
    assert_eq!(count("SELECT count(*) FROM parent"), 1);
    assert_eq!(count("SELECT count(*) FROM child"), 1);

    let active = stage(
        "begin",
        transaction
            .begin(BeginTransactionRequest {
                session_id: session.clone(),
                ..Default::default()
            })
            .await,
    );
    let rejected = data
        .execute_table_action(request.clone())
        .await
        .unwrap_err();
    assert_eq!(error_code_of(&rejected), Some("transaction.already_active"));
    stage(
        "rollback",
        transaction
            .rollback(TransactionRef {
                transaction_id: active.transaction_id,
            })
            .await,
    );

    let mut params = server.params();
    params.properties.insert("read_only".into(), "true".into());
    let read_only = stage(
        "connect read-only",
        connections.connect(connect(params)).await,
    );
    let rejected = data
        .execute_table_action(checked_request(&read_only.session_id, "a.b"))
        .await
        .unwrap_err();
    assert_eq!(error_code_of(&rejected), Some("table_data.read_only"));
    assert_eq!(count(r#"SELECT count(*) FROM "a.b""#), 1);
    assert_eq!(count("SELECT count(*) FROM audit"), 0);

    stage("confirmed DELETE", data.execute_table_action(request).await);
    assert_eq!(count(r#"SELECT count(*) FROM "a.b""#), 0);
    assert_eq!(count("SELECT count(*) FROM audit"), 1);
    observer
        .execute(r#"INSERT INTO "a.b" DEFAULT VALUES"#, [])
        .unwrap();
    assert_eq!(count(r#"SELECT id FROM "a.b""#), 2);
    drop(observer);
    server.stop().await;
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires SQARVO_QUERY_TEST_EXE pointing to the Windows query lifecycle test"]
async fn windows_cpp_query_lifecycle() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let executable = PathBuf::from(std::env::var_os("SQARVO_QUERY_TEST_EXE").expect("客户端路径"));
    assert!(executable.is_absolute() && executable.is_file());
    let server = E2eServer::start();
    let mut child = tokio::process::Command::new(executable)
        .arg("--isolated-sqlite")
        .arg(server.address.port().to_string())
        .arg(&server.database)
        .current_dir(server.dir.as_ref().expect("临时目录").path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("启动查询生命周期测试");
    let mut input = child.stdin.take().expect("匿名管道");
    input
        .write_all(server.token.expose().as_bytes())
        .await
        .expect("测试认证");
    input.write_all(b"\n").await.expect("结束握手");
    let output = child.stdout.take().expect("查询事件管道");
    let mut lines = BufReader::new(output.take(8192)).lines();
    let mut scenarios = ["cancel", "close", "timeout"].into_iter();
    let mut pending = None;
    let status = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = lines.next_line().await.expect("读取查询事件") {
            if let Some(event) = line.strip_prefix("FETCH ") {
                assert!(pending.is_none());
                let (scenario, session) = event.split_once(' ').expect("续批场景与会话");
                let expected = scenarios.next().expect("额外的续批场景");
                assert_eq!(scenario, expected);
                wait_for_fetch(&server, session).await;
                pending = Some(expected);
                input.write_all(b"READY\n").await.expect("应答在途请求");
            } else if line == "DRAIN" {
                let scenario = pending.take().expect("尚未确认在途请求");
                assert_eq!(server.sessions.active_count().await, 1);
                assert_eq!(server.queries.active(), 0, "断开前尚有查询登记");
                eprintln!("已验证续批 {scenario} 后同一会话可用、查询登记清空");
                input.write_all(b"READY\n").await.expect("核对查询清理");
            }
        }
        child.wait().await.expect("等待查询客户端")
    })
    .await
    .expect("查询客户端超时");
    assert!(
        pending.is_none() && scenarios.next().is_none(),
        "续批场景未完成"
    );
    assert!(status.success(), "查询客户端返回 {status}");
    assert_eq!(server.sessions.active_count().await, 0, "会话未释放");
    assert_eq!(server.queries.active(), 0, "查询登记未清空");
    server.stop().await;
}
