//! Deterministic checks at the unary RPC / driver ownership boundary.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId};
use sqarvo_connection::{RowChangeBatches, SessionManager, SessionSummary};
use sqarvo_driver_api::driver::{CommandReply, QueryCancellation};
use sqarvo_driver_api::{
    Capabilities, Cell, ConnectionParams, ConnectionTestReport, Driver, DriverDescriptor, DriverId,
    DriverSession, ExecuteRequest, ExecutionStart, ResultBatch, RowChangeCancel, Secret,
    StatementSummary, Value,
};
use sqarvo_drivers::DriverRegistry;
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::error::ERROR_CODE_METADATA_KEY;
use sqarvo_rpc_server::proto::services::v1::connection_service_server::ConnectionService;
use sqarvo_rpc_server::proto::services::v1::query_service_server::QueryService;
use sqarvo_rpc_server::proto::services::v1::{
    CancelQueryRequest, ConnectRequest, ConnectionParams as RpcParams, DisconnectRequest,
    ExecuteQueryRequest, ExecuteQueryResponse, ExecuteScriptRequest, FetchBatchRequest,
};
use sqarvo_rpc_server::services::{connection::ConnectionServiceImpl, query::QueryServiceImpl};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;
use tonic::{Code, Request, Response, Status};

const TEST_LIMIT: Duration = Duration::from_secs(5);
const QUEUED: &str = "SELECT 'queued'";
const LATE_CURSOR: &str = "SELECT 'late cursor'";
const CURSOR: &str = "SELECT 'cursor'";
const BAD_TIMESTAMP: &str = "SELECT 'out of range timestamp'";
const BAD_CLOSE: &str = "SELECT 'close failure'";
const PANIC: &str = "SELECT 'synthetic panic'";
const LOST_ACK: &str = "SELECT 'worker lost before acknowledgement'";
const PENDING_RETIREMENT: &str = "SELECT 'worker still closing'";

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Catalog(SessionId),
    Queued(QueryId),
    Started(QueryId),
    FirstBatch(QueryId),
    Cancelled(QueryId),
    Discarded(QueryId),
    Retired(SessionId),
    CloseUnconfirmed(SessionId),
    AwaitingRetirement(SessionId),
    Closed(SessionId),
}

struct DriverProbe {
    events: mpsc::Sender<Event>,
    allow_execute: Semaphore,
}

impl DriverProbe {
    fn record(&self, event: Event) {
        self.events.try_send(event).expect("test event channel");
    }
}

struct ProbeDriver {
    descriptor: DriverDescriptor,
    probe: Arc<DriverProbe>,
}

#[async_trait]
impl Driver for ProbeDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        _params: &ConnectionParams,
        _secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        unreachable!("test opens the synthetic session directly")
    }

    async fn connect(
        &self,
        _params: &ConnectionParams,
        _secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        Ok(Box::new(ProbeSession {
            id: SessionId::new(),
            probe: Arc::clone(&self.probe),
            cursor: Mutex::new(None),
            failed_join: AtomicBool::new(false),
            pending_retirement: AtomicBool::new(false),
        }))
    }
}

struct ProbeSession {
    id: SessionId,
    probe: Arc<DriverProbe>,
    cursor: Mutex<Option<(QueryId, bool)>>,
    failed_join: AtomicBool,
    pending_retirement: AtomicBool,
}

#[async_trait]
impl DriverSession for ProbeSession {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn use_catalog(&self, catalog: &str) -> Result<()> {
        self.probe.record(Event::Catalog(self.id));
        if catalog == "lost_ack" {
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "Synthetic catalog reply loss",
            ));
        }
        assert_eq!(catalog, "synthetic");
        self.probe.allow_execute.acquire().await.unwrap().forget();
        Ok(())
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        let id = request.query_id;
        self.probe.record(Event::Started(id));
        if request.sql == PENDING_RETIREMENT {
            self.pending_retirement.store(true, Ordering::Relaxed);
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "Synthetic worker closed for admission",
            ));
        }
        if request.sql == LATE_CURSOR {
            // Model a native operation that returns one last result after interrupt.
            self.probe.allow_execute.acquire().await.unwrap().forget();
        }
        assert!(
            self.cursor
                .lock()
                .unwrap()
                .replace((id, request.sql == BAD_CLOSE))
                .is_none()
        );
        assert_ne!(
            request.sql, PANIC,
            "synthetic driver unwind after opening a cursor"
        );
        if request.sql == LOST_ACK {
            self.failed_join.store(true, Ordering::Relaxed);
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "Synthetic actor exit",
            ));
        }
        let value = match request.sql.as_str() {
            BAD_TIMESTAMP | BAD_CLOSE => {
                Value::Timestamp(time::OffsetDateTime::from_unix_timestamp(32_503_680_000).unwrap())
            }
            _ => Value::Int(1),
        };
        self.probe.record(Event::FirstBatch(id));
        Ok(ExecutionStart::single(
            StatementSummary {
                index: 0,
                sql_preview: request.sql,
                columns: Vec::new(),
                rows_affected: None,
                has_result_set: true,
                elapsed: None,
            },
            Some(ResultBatch {
                statement_index: 0,
                rows: vec![vec![Cell::new(value)]],
                next_cursor: Some("next".to_owned()),
                has_more: true,
            }),
        ))
    }

    async fn execute_cancellable(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        assert_eq!(request.query_id, cancel.id());
        if request.sql == QUEUED {
            self.probe.record(Event::Queued(request.query_id));
            self.probe.allow_execute.acquire().await.unwrap().forget();
        }
        if cancel.is_cancelled() {
            return Err(Error::new(
                ErrorCode::QUERY_CANCELLED,
                ErrorCategory::Cancelled,
                "Query canceled",
            ));
        }
        self.execute(request).await
    }

    async fn session_context(&self) -> Result<sqarvo_driver_api::SessionContext> {
        Ok(sqarvo_driver_api::SessionContext {
            default_catalog: Some("synthetic".into()),
            catalog_kind: sqarvo_driver_api::CatalogKind::Database,
            sql_mode: None,
            transaction_open: Some(false),
        })
    }

    fn dispatch_script(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        self.probe.record(Event::Started(request.query_id));
        let probe = self.probe.clone();
        let retiring = request.sql == PENDING_RETIREMENT;
        if retiring {
            self.pending_retirement.store(true, Ordering::Relaxed);
        }
        Ok(Box::pin(async move {
            if retiring {
                return Err(Error::not_found(
                    ErrorCode::SESSION_NOT_FOUND,
                    "Synthetic worker lost",
                ));
            }
            probe.allow_execute.acquire().await.unwrap().forget();
            if cancel.is_cancelled() {
                return Err(Error::new(
                    ErrorCode::QUERY_CANCELLED,
                    ErrorCategory::Cancelled,
                    "Cancelled",
                ));
            }
            Ok(ExecutionStart::script_complete())
        }))
    }

    async fn fetch(
        &self,
        id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        _max_rows: u32,
    ) -> Result<ResultBatch> {
        assert_eq!(cursor, Some("next"));
        assert_eq!(self.cursor.lock().unwrap().take(), Some((*id, false)));
        Ok(ResultBatch {
            statement_index,
            rows: vec![vec![Cell::new(Value::Int(2))]],
            next_cursor: None,
            has_more: false,
        })
    }

    async fn cancel(&self, id: &QueryId) -> Result<()> {
        self.probe.record(Event::Cancelled(*id));
        Ok(())
    }

    async fn close_query(&self, id: &QueryId) -> Result<()> {
        let mut cursor = self.cursor.lock().unwrap();
        assert_eq!(cursor.as_ref().map(|(id, _)| id), Some(id));
        if cursor.as_ref().is_some_and(|(_, fail)| *fail) {
            return Err(Error::internal("Synthetic cursor close failure"));
        }
        cursor.take();
        self.probe.record(Event::Discarded(*id));
        Ok(())
    }

    fn retire_unsettled_operation(&self) {
        self.probe.record(Event::Retired(self.id));
    }

    async fn wait_unsettled_operation_retired(&self) -> bool {
        self.probe.record(Event::AwaitingRetirement(self.id));
        self.probe.allow_execute.acquire().await.unwrap().forget();
        self.pending_retirement.store(false, Ordering::Relaxed);
        true
    }

    async fn close(&self) -> Result<()> {
        self.cursor.lock().unwrap().take();
        if self.pending_retirement.load(Ordering::Relaxed) {
            self.probe.record(Event::CloseUnconfirmed(self.id));
            return Err(Error::new(
                ErrorCode::from_static("test.close_unconfirmed"),
                ErrorCategory::Timeout,
                "Synthetic worker still closing",
            ));
        }
        if self.failed_join.swap(false, Ordering::Relaxed) {
            self.probe.record(Event::CloseUnconfirmed(self.id));
            return Err(Error::internal("Synthetic actor join error"));
        }
        self.probe.record(Event::Closed(self.id));
        Ok(())
    }
}

struct Fixture {
    sessions: Arc<SessionManager>,
    registry: Arc<QueryRegistry>,
    batches: Arc<RowChangeBatches>,
    query: QueryServiceImpl,
    connection: ConnectionServiceImpl,
    probe: Arc<DriverProbe>,
    events: mpsc::Receiver<Event>,
}

impl Fixture {
    fn new() -> Self {
        let (events, receive) = mpsc::channel(32);
        let probe = Arc::new(DriverProbe {
            events,
            allow_execute: Semaphore::new(0),
        });
        let mut drivers = DriverRegistry::new();
        drivers
            .register(Arc::new(ProbeDriver {
                descriptor: DriverDescriptor {
                    id: DriverId::new("query-probe").unwrap(),
                    display_name: "Synthetic Execute driver".to_owned(),
                    version: "0.0.0-test".to_owned(),
                    supported_databases: Vec::new(),
                    capabilities: Capabilities {
                        session_catalog_switch: true,
                        ..Capabilities::default()
                    },
                },
                probe: Arc::clone(&probe),
            }))
            .unwrap();
        let sessions = Arc::new(SessionManager::new(Arc::new(drivers)));
        let registry = Arc::new(QueryRegistry::new(QueryLimits::default()));
        let batches = Arc::new(RowChangeBatches::with_default_limit());
        Self {
            query: QueryServiceImpl::with_batches(
                Arc::clone(&sessions),
                Arc::clone(&registry),
                Arc::clone(&batches),
            ),
            connection: ConnectionServiceImpl::new(
                Arc::clone(&sessions),
                Arc::clone(&registry),
                Arc::clone(&batches),
            ),
            sessions,
            registry,
            batches,
            probe,
            events: receive,
        }
    }

    async fn connect(&self) -> SessionSummary {
        let session = self
            .connection
            .connect(Request::new(ConnectRequest {
                params: Some(RpcParams {
                    driver_id: "query-probe".to_owned(),
                    host: "synthetic".to_owned(),
                    ..RpcParams::default()
                }),
                ..ConnectRequest::default()
            }))
            .await
            .unwrap()
            .into_inner();
        self.sessions
            .acquire(&session.session_id.parse().unwrap())
            .await
            .unwrap()
            .summary()
    }
}

async fn event(events: &mut mpsc::Receiver<Event>) -> Event {
    timeout(TEST_LIMIT, events.recv())
        .await
        .expect("driver event deadline")
        .unwrap()
}

async fn expect_start(events: &mut mpsc::Receiver<Event>) -> QueryId {
    let Event::Started(id) = event(events).await else {
        panic!("expected driver execution")
    };
    id
}

async fn wait_for_count(registry: &QueryRegistry, count: usize) {
    timeout(TEST_LIMIT, async {
        while registry.active() != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("registration count did not settle");
}

fn execute(
    query: &QueryServiceImpl,
    session: SessionId,
    sql: &str,
    timeout_millis: u32,
) -> impl Future<Output = std::result::Result<Response<ExecuteQueryResponse>, Status>> {
    query.execute(Request::new(ExecuteQueryRequest {
        session_id: session.to_string(),
        sql: sql.to_owned(),
        timeout_millis,
        ..ExecuteQueryRequest::default()
    }))
}

#[tokio::test]
async fn dropping_request_waiting_for_session_lock_releases_slot_without_dispatch() {
    let fixture = Fixture::new();
    let session = fixture.connect().await;
    let handle = fixture.sessions.acquire(&session.session_id).await.unwrap();
    let lease = handle.lock_query().await.unwrap();

    let mut request = Box::pin(execute(&fixture.query, session.session_id, CURSOR, 0));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    assert_eq!(fixture.registry.active(), 1);
    drop(request);

    wait_for_count(&fixture.registry, 0).await;
    drop(lease);
    assert!(fixture.events.is_empty());
}

#[tokio::test]
async fn timeout_revokes_queued_command_and_keeps_slot_until_acknowledged() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let mut request = Box::pin(execute(&fixture.query, session.session_id, QUEUED, 200));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    let Event::Queued(id) = event(&mut fixture.events).await else {
        panic!("expected a queued command")
    };

    let status = request.await.unwrap_err();
    assert_eq!(status.code(), Code::DeadlineExceeded);
    assert_eq!(event(&mut fixture.events).await, Event::Cancelled(id));
    assert_eq!(fixture.registry.active(), 1);
    fixture.probe.allow_execute.add_permits(1);

    wait_for_count(&fixture.registry, 0).await;
    assert!(
        fixture.events.is_empty(),
        "revoked SQL reached native execution"
    );
}

#[tokio::test]
async fn dropped_request_settles_catalog_switch_without_sending_sql() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let mut request = Box::pin(fixture.query.execute(Request::new(ExecuteQueryRequest {
        session_id: session.session_id.to_string(),
        catalog: "synthetic".to_owned(),
        sql: CURSOR.to_owned(),
        ..ExecuteQueryRequest::default()
    })));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Catalog(session.session_id)
    );
    drop(request);

    assert!(matches!(
        event(&mut fixture.events).await,
        Event::Cancelled(_)
    ));
    assert_eq!(fixture.registry.active(), 1);
    fixture.probe.allow_execute.add_permits(1);
    wait_for_count(&fixture.registry, 0).await;
    assert!(
        fixture.events.is_empty(),
        "SQL was sent after the catalog reply"
    );
}

#[tokio::test]
async fn request_dropped_after_first_batch_discards_unclaimed_cursor() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let mut request = Box::pin(execute(&fixture.query, session.session_id, CURSOR, 0));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    let id = expect_start(&mut fixture.events).await;
    assert_eq!(event(&mut fixture.events).await, Event::FirstBatch(id));
    assert_eq!(fixture.registry.cursor_session(&id), None);

    // The worker has sent the response, but the RPC future has not accepted it.
    drop(request);
    assert_eq!(event(&mut fixture.events).await, Event::Discarded(id));
    wait_for_count(&fixture.registry, 0).await;
}

#[tokio::test]
async fn explicit_cancel_during_first_batch_discards_late_cursor() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let mut request = Box::pin(execute(&fixture.query, session.session_id, LATE_CURSOR, 0));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    let id = expect_start(&mut fixture.events).await;
    for _ in 0..2 {
        fixture
            .query
            .cancel(Request::new(CancelQueryRequest {
                query_id: id.to_string(),
            }))
            .await
            .unwrap();
    }
    assert_eq!(event(&mut fixture.events).await, Event::Cancelled(id));
    assert_eq!(fixture.registry.active(), 1);
    fixture.probe.allow_execute.add_permits(1);

    let status = timeout(TEST_LIMIT, request).await.unwrap().unwrap_err();
    assert_eq!(status.code(), Code::Cancelled);
    assert_eq!(
        status.metadata().get(ERROR_CODE_METADATA_KEY).unwrap(),
        ErrorCode::QUERY_CANCELLED.as_str()
    );
    assert_eq!(event(&mut fixture.events).await, Event::FirstBatch(id));
    assert_eq!(event(&mut fixture.events).await, Event::Discarded(id));
    assert_eq!(fixture.registry.active(), 0);
    assert!(
        fixture.events.is_empty(),
        "cancel was dispatched more than once"
    );
}

#[tokio::test]
async fn disconnect_settles_first_batch_before_closing_and_preserves_other_cursor() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let other = fixture.connect().await;
    let response = execute(&fixture.query, other.session_id, CURSOR, 0)
        .await
        .unwrap()
        .into_inner();
    let other_query = expect_start(&mut fixture.events).await;
    assert_eq!(
        event(&mut fixture.events).await,
        Event::FirstBatch(other_query)
    );
    assert_eq!(response.query_id, other_query.to_string());

    let mut request = Box::pin(execute(&fixture.query, session.session_id, LATE_CURSOR, 0));
    assert!(matches!(futures_util::poll!(&mut request), Poll::Pending));
    let id = expect_start(&mut fixture.events).await;
    let mut disconnect = Box::pin(
        fixture
            .connection
            .disconnect(Request::new(DisconnectRequest {
                connection_id: session.connection_id.to_string(),
            })),
    );
    assert!(matches!(
        futures_util::poll!(&mut disconnect),
        Poll::Pending
    ));
    assert_eq!(event(&mut fixture.events).await, Event::Cancelled(id));
    fixture.probe.allow_execute.add_permits(1);

    timeout(TEST_LIMIT, disconnect).await.unwrap().unwrap();
    assert_eq!(
        timeout(TEST_LIMIT, request)
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    assert_eq!(event(&mut fixture.events).await, Event::FirstBatch(id));
    assert_eq!(event(&mut fixture.events).await, Event::Discarded(id));
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Closed(session.session_id)
    );
    assert_eq!(fixture.registry.active(), 1);

    let last = fixture
        .query
        .fetch_batch(Request::new(FetchBatchRequest {
            query_id: response.query_id,
            page_token: response.page_token,
            statement_index: 0,
            max_rows: 1,
        }))
        .await
        .unwrap()
        .into_inner();
    assert!(last.complete);
    assert_eq!(last.rows.len(), 1);
    assert_eq!(fixture.registry.active(), 0);
}

#[tokio::test]
async fn mapping_failure_discards_cursor_before_releasing_registration() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let status = execute(&fixture.query, session.session_id, BAD_TIMESTAMP, 0)
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Internal);
    assert!(status.message().contains("supported wire range"));
    let id = expect_start(&mut fixture.events).await;
    assert_eq!(event(&mut fixture.events).await, Event::FirstBatch(id));
    assert_eq!(event(&mut fixture.events).await, Event::Discarded(id));
    assert_eq!(fixture.registry.active(), 0);
    assert_eq!(fixture.sessions.active_count().await, 1);
}

#[tokio::test]
async fn driver_unwind_retires_only_the_unsettled_session() {
    assert_retires_session(PANIC).await;
}

#[tokio::test]
async fn unconfirmed_discard_retires_only_the_unsettled_session() {
    assert_retires_session(BAD_CLOSE).await;
}

#[tokio::test]
async fn lost_actor_reply_retires_only_the_unsettled_session() {
    assert_retires_session(LOST_ACK).await;
}

#[tokio::test]
async fn failed_execute_returns_while_retirement_keeps_its_slot() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let status = timeout(
        TEST_LIMIT,
        execute(&fixture.query, session.session_id, PENDING_RETIREMENT, 0),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(status.code(), Code::NotFound);
    expect_start(&mut fixture.events).await;
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Retired(session.session_id)
    );
    for _ in 0..2 {
        assert_eq!(
            event(&mut fixture.events).await,
            Event::CloseUnconfirmed(session.session_id)
        );
    }
    assert_eq!(
        event(&mut fixture.events).await,
        Event::AwaitingRetirement(session.session_id)
    );
    assert_eq!(fixture.registry.active(), 1);
    fixture.probe.allow_execute.add_permits(1);
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Closed(session.session_id)
    );
    wait_for_count(&fixture.registry, 0).await;
}

#[tokio::test]
async fn lost_catalog_reply_retires_session_and_cancels_only_its_row_batches() {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let other = fixture.connect().await;
    let target_batch = RowChangeCancel::new();
    let other_batch = RowChangeCancel::new();
    fixture
        .batches
        .register(
            QueryId::new(),
            session.session_id,
            Some(target_batch.clone()),
        )
        .unwrap();
    fixture
        .batches
        .register(QueryId::new(), other.session_id, Some(other_batch.clone()))
        .unwrap();

    let result = fixture.query.execute(Request::new(ExecuteQueryRequest {
        session_id: session.session_id.to_string(),
        catalog: "lost_ack".to_owned(),
        sql: CURSOR.to_owned(),
        ..ExecuteQueryRequest::default()
    }));
    let status = timeout(TEST_LIMIT, result).await.unwrap().unwrap_err();
    assert_eq!(status.code(), Code::NotFound);
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Catalog(session.session_id)
    );
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Retired(session.session_id)
    );
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Closed(session.session_id)
    );
    assert!(
        fixture.events.is_empty(),
        "SQL was dispatched following an unconfirmed switch"
    );
    assert_eq!(fixture.registry.active(), 0);
    assert_eq!(fixture.batches.active(), 1);
    assert!(target_batch.is_cancelled());
    assert!(!other_batch.is_cancelled());
    assert!(fixture.sessions.acquire(&session.session_id).await.is_err());
    assert!(fixture.sessions.acquire(&other.session_id).await.is_ok());
}

async fn assert_retires_session(sql: &str) {
    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let other = fixture.connect().await;
    let status = timeout(
        TEST_LIMIT,
        execute(&fixture.query, session.session_id, sql, 0),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(
        status.code(),
        if sql == LOST_ACK {
            Code::NotFound
        } else {
            Code::Internal
        }
    );
    let id = expect_start(&mut fixture.events).await;
    if sql == BAD_CLOSE {
        assert_eq!(event(&mut fixture.events).await, Event::FirstBatch(id));
    }
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Retired(session.session_id)
    );
    if sql == LOST_ACK {
        assert_eq!(
            event(&mut fixture.events).await,
            Event::CloseUnconfirmed(session.session_id)
        );
    }
    assert_eq!(
        event(&mut fixture.events).await,
        Event::Closed(session.session_id)
    );
    assert_eq!(fixture.registry.active(), 0);
    assert_eq!(fixture.sessions.list().await.len(), 1);
    assert!(fixture.sessions.acquire(&session.session_id).await.is_err());
    assert!(fixture.sessions.acquire(&other.session_id).await.is_ok());
}

fn script_profile(host: &str) -> sqarvo_local_store::ConnectionProfile {
    sqarvo_local_store::ConnectionProfile {
        profile_id: uuid::Uuid::nil(),
        revision: 0,
        name: host.into(),
        params: ConnectionParams {
            driver_id: DriverId::new("query-probe").unwrap(),
            host: host.into(),
            port: 0,
            database: None,
            username: None,
            credential_ref: None,
            tls: sqarvo_driver_api::TlsMode::Unspecified,
            tls_server_name: None,
            properties: std::collections::BTreeMap::new(),
        },
        file_path: String::new(),
        display_name: None,
        last_used: None,
    }
}

async fn assert_unrelated_profile_save_during_script(sql: &str, cancel: bool) {
    use sqarvo_local_store::{AppPaths, MemoryCredentialStore, ProfileStore};

    let mut fixture = Fixture::new();
    let session = fixture.connect().await;
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(
        root.path().join("config"),
        root.path().join("data"),
        root.path().join("run"),
    );
    let store = ProfileStore::new(&paths);
    let target = store.save(script_profile("synthetic"), None).unwrap();
    let other = script_profile("unrelated");
    let services = sqarvo_rpc_server::Services::new(
        Arc::clone(&fixture.sessions),
        Arc::new(DriverRegistry::new()),
        Arc::clone(&fixture.registry),
        Arc::new(MemoryCredentialStore::new()),
    )
    .with_profile_store(store.clone());
    let query = Arc::new(services.query);
    let dispatch = Arc::clone(&query);
    let sql = sql.to_owned();
    let retiring = sql == PENDING_RETIREMENT;
    let id = session.session_id;
    let rpc = tokio::spawn(async move {
        dispatch
            .execute_script(Request::new(ExecuteScriptRequest {
                session_id: id.to_string(),
                sql,
                catalog: "synthetic".into(),
                profile_id: target.profile_id.to_string(),
                profile_revision: target.revision,
            }))
            .await
    });
    let id = expect_start(&mut fixture.events).await;
    if retiring {
        assert_eq!(
            event(&mut fixture.events).await,
            Event::Retired(session.session_id)
        );
        for _ in 0..2 {
            assert_eq!(
                event(&mut fixture.events).await,
                Event::CloseUnconfirmed(session.session_id)
            );
        }
        assert_eq!(
            event(&mut fixture.events).await,
            Event::AwaitingRetirement(session.session_id)
        );
        assert_eq!(fixture.registry.active(), 1);
    } else if cancel {
        query
            .cancel(Request::new(CancelQueryRequest {
                query_id: id.to_string(),
            }))
            .await
            .unwrap();
        assert_eq!(event(&mut fixture.events).await, Event::Cancelled(id));
        assert!(!rpc.is_finished());
    } else {
        assert!(!rpc.is_finished());
    }
    let saved = tokio::task::spawn_blocking(move || store.save(other, None))
        .await
        .unwrap();
    fixture.probe.allow_execute.add_permits(1);
    let result = timeout(TEST_LIMIT, rpc).await.unwrap().unwrap();
    if retiring {
        assert_eq!(result.unwrap_err().code(), Code::NotFound);
        assert_eq!(
            event(&mut fixture.events).await,
            Event::Closed(session.session_id)
        );
    } else if cancel {
        assert_eq!(result.unwrap_err().code(), Code::Cancelled);
    } else {
        assert!(result.is_ok());
    }
    wait_for_count(&fixture.registry, 0).await;
    assert_eq!(
        saved
            .expect("unrelated profile remains writable during script settlement")
            .name,
        "unrelated"
    );
}

#[tokio::test]
async fn running_script_does_not_lock_unrelated_profiles() {
    assert_unrelated_profile_save_during_script("SELECT 1", false).await;
}

#[tokio::test]
async fn cancelling_script_does_not_lock_unrelated_profiles() {
    assert_unrelated_profile_save_during_script("SELECT 1", true).await;
}

#[tokio::test]
async fn retiring_script_does_not_lock_unrelated_profiles() {
    assert_unrelated_profile_save_during_script(PENDING_RETIREMENT, false).await;
}
