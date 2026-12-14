//! One-shot authorization tests with synthetic profiles and a database-free driver.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sqarvo_common::{SessionId, TransactionId};
use sqarvo_connection::SessionManager;
use sqarvo_driver_api::driver::{CommandReply, ExplainFormat};
use sqarvo_driver_api::{
    Capabilities, CatalogKind, Cell, ConnectionParams, ConnectionTestReport, Driver,
    DriverDescriptor, DriverId, DriverSession, ExecuteRequest, ExecutionStart, IsolationLevel,
    ParameterizedExecuteRequest, ResultBatch, Secret, SessionContext, StatementSummary, TlsMode,
    TransactionOptions, Value as DbValue, WriteDialect,
};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::file_lock::{LockMode, try_lock};
use sqarvo_local_store::{
    AppPaths, CredentialStore, McpAccessPolicy, MemoryCredentialStore, ProfileStore,
};
use tokio::sync::Notify;
use tokio::time::timeout;
use uuid::Uuid;

use super::*;
use crate::audit::RotationPolicy;
use crate::tools::{explain, query};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PauseAt {
    Connect,
    Preflight,
    DmlReply,
    DiagnosticsReply,
    CommitReply,
    ReadSetup,
    SqlExecute,
    SqlFetch,
    SqlClose,
    #[default]
    Never,
}

impl PauseAt {
    fn stalls_sql(self) -> bool {
        matches!(self, Self::SqlExecute | Self::SqlFetch | Self::SqlClose)
    }
}

#[derive(Clone, Copy)]
struct MysqlFixture {
    strict: bool,
    diagnostics_visible: bool,
    diagnostics: Option<u64>,
    write_grant: bool,
}

impl Default for MysqlFixture {
    fn default() -> Self {
        Self {
            strict: true,
            diagnostics_visible: true,
            diagnostics: Some(0),
            write_grant: true,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PostgresFixture {
    lose_commit_reply: bool,
}

#[derive(Default)]
struct DriverState {
    pause: PauseAt,
    paused: Notify,
    resume: Notify,
    close_entered: Notify,
    close_resume: Notify,
    cancel_entered: Notify,
    mysql: Option<MysqlFixture>,
    postgres: Option<PostgresFixture>,
    schema_oid: AtomicI64,
    closes: AtomicUsize,
    retired: AtomicBool,
    read_only_transaction: AtomicBool,
    profile_lock: PathBuf,
    begins: AtomicUsize,
    inspections: AtomicUsize,
    writes: AtomicUsize,
    commits: AtomicUsize,
    rollbacks: AtomicUsize,
    unguarded: AtomicUsize,
    aborts: AtomicUsize,
    target_connections: AtomicUsize,
}

impl DriverState {
    async fn pause(&self, at: PauseAt) {
        if self.pause == at {
            self.paused.notify_one();
            self.resume.notified().await;
        }
    }

    fn observe_dispatch(&self, count: &AtomicUsize) {
        count.fetch_add(1, Ordering::Relaxed);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.profile_lock)
            .unwrap();
        if try_lock(&file, LockMode::Exclusive).unwrap() {
            self.unguarded.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct RecordingDriver {
    descriptor: DriverDescriptor,
    state: Arc<DriverState>,
}

#[async_trait]
impl Driver for RecordingDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        _: &ConnectionParams,
        _: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        unreachable!("the fixture connects through the Driver SPI")
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        _: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        self.state.pause(PauseAt::Connect).await;
        Ok(Box::new(RecordingSession {
            id: SessionId::new(),
            state: Arc::clone(&self.state),
            database: params.database.clone(),
            stall_sql: self.state.pause.stalls_sql()
                && params.port == 1
                && self
                    .state
                    .target_connections
                    .fetch_add(1, Ordering::Relaxed)
                    == 0,
        }))
    }
}

struct RecordingSession {
    id: SessionId,
    state: Arc<DriverState>,
    database: Option<String>,
    stall_sql: bool,
}

fn execution_start(affected: Option<u64>) -> ExecutionStart {
    ExecutionStart::single(
        StatementSummary {
            index: 0,
            sql_preview: String::new(),
            columns: vec![],
            rows_affected: affected,
            has_result_set: affected.is_none(),
            elapsed: None,
        },
        affected.is_none().then(|| ResultBatch {
            statement_index: 0,
            rows: vec![vec![Cell::new(sqarvo_driver_api::Value::Int(1))]],
            next_cursor: None,
            has_more: false,
        }),
    )
}

fn scalar_execution(value: DbValue) -> ExecutionStart {
    let mut start = execution_start(None);
    start.first_batch.as_mut().unwrap().rows = vec![vec![Cell::new(value)]];
    start
}

fn cells(values: Vec<DbValue>) -> ExecutionStart {
    let mut start = execution_start(None);
    start.first_batch.as_mut().unwrap().rows = vec![values.into_iter().map(Cell::new).collect()];
    start
}

impl RecordingSession {
    async fn postgres_probe(&self, request: &ParameterizedExecuteRequest) -> ExecutionStart {
        let sql = request.sql.trim_start();
        if sql.starts_with("SET LOCAL") {
            execution_start(Some(0))
        } else if sql.starts_with("SELECT pg_catalog.current_database()") {
            assert_eq!(request.params[0], DbValue::Text("main".into()));
            cells(vec![DbValue::Bool(true); 3])
        } else if sql.contains("pg_get_object_address") {
            assert_eq!(request.params, [DbValue::Text("fixture_schema".into())]);
            if self.state.inspections.fetch_add(1, Ordering::Relaxed) == 0 {
                self.state.pause(PauseAt::Preflight).await;
            }
            scalar_execution(DbValue::Int(self.state.schema_oid.load(Ordering::Relaxed)))
        } else if sql.starts_with("SELECT n.oid::bigint") {
            assert_eq!(request.params, [DbValue::Text("fixture_schema".into())]);
            cells(vec![
                DbValue::Int(self.state.schema_oid.load(Ordering::Relaxed)),
                DbValue::Bool(true),
                DbValue::Bool(true),
            ])
        } else if sql.starts_with("SELECT c.oid::bigint") {
            scalar_execution(DbValue::Int(30_002))
        } else if sql.starts_with("LOCK TABLE ONLY") {
            assert!(sql.contains(r#""fixture_schema"."things""#));
            execution_start(Some(0))
        } else if sql.starts_with("SELECT pg_catalog.has_schema_privilege") {
            cells(vec![DbValue::Bool(true); 2])
        } else if sql.starts_with("SELECT pg_catalog.count(a.attnum)") {
            cells(vec![
                DbValue::Int(1),
                DbValue::Bool(true),
                DbValue::Text(r#"{"id":23}"#.into()),
            ])
        } else {
            panic!("unexpected PostgreSQL preflight statement")
        }
    }
}

#[async_trait]
impl DriverSession for RecordingSession {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        if matches!(
            request.sql.as_str(),
            "SELECT 1" | "EXPLAIN FORMAT=TRADITIONAL SELECT 1"
        ) {
            if self.stall_sql {
                self.state.pause(PauseAt::SqlExecute).await;
            }
            let mut result = execution_start(None);
            if self.stall_sql && self.state.pause == PauseAt::SqlFetch {
                let batch = result.first_batch.as_mut().unwrap();
                batch.has_more = true;
                batch.next_cursor = Some("next".into());
            }
            return Ok(result);
        }
        assert_eq!(request.sql, "SHOW COUNT(*) WARNINGS");
        let mysql = self
            .state
            .mysql
            .expect("only MySQL reads native diagnostics");
        if self.state.writes.load(Ordering::Relaxed) == 0 {
            return Ok(scalar_execution(DbValue::UInt(u64::from(
                mysql.diagnostics_visible,
            ))));
        }
        self.state.pause(PauseAt::DiagnosticsReply).await;
        Ok(mysql.diagnostics.map_or_else(
            || execution_start(Some(0)),
            |count| scalar_execution(DbValue::UInt(count)),
        ))
    }

    async fn fetch(&self, _: &QueryId, _: u32, _: Option<&str>, _: u32) -> Result<ResultBatch> {
        if self.stall_sql {
            self.state.pause(PauseAt::SqlFetch).await;
        }
        unreachable!("synthetic preflight results contain exactly one row")
    }

    async fn cancel(&self, _: &QueryId) -> Result<()> {
        if self.stall_sql {
            self.state.cancel_entered.notify_one();
            if self.state.pause == PauseAt::SqlExecute {
                pending::<()>().await;
            }
        }
        Ok(())
    }

    async fn close_query(&self, _: &QueryId) -> Result<()> {
        if self.stall_sql {
            self.state.pause(PauseAt::SqlClose).await;
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        self.state.closes.fetch_add(1, Ordering::Relaxed);
        if self.state.pause == PauseAt::ReadSetup || self.stall_sql {
            self.state.close_entered.notify_one();
            self.state.close_resume.notified().await;
        }
        Ok(())
    }

    async fn abort_isolated(&self) -> bool {
        if self.state.postgres.is_some() {
            self.state.retired.store(true, Ordering::Relaxed);
            return true;
        }
        if self.state.pause == PauseAt::ReadSetup {
            self.state.aborts.fetch_add(1, Ordering::Relaxed);
            self.state.close_resume.notify_one();
            true
        } else {
            false
        }
    }

    fn write_dialect(&self) -> Option<WriteDialect> {
        Some(if self.state.mysql.is_some() {
            WriteDialect::MySql
        } else {
            WriteDialect::Sqlite
        })
    }

    fn explain_format(&self) -> Option<ExplainFormat> {
        self.state.mysql.map(|_| ExplainFormat::Standard)
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        let delimiter = if self.state.mysql.is_some() { '`' } else { '"' };
        Some(format!(
            "{delimiter}{}{delimiter}",
            name.replace(delimiter, &delimiter.to_string().repeat(2))
        ))
    }

    async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        if self.state.postgres.is_some() {
            return Ok(self.postgres_probe(&request).await);
        }
        if let Some(mysql) = self.state.mysql {
            let sql = request.sql.as_str();
            if sql == "SELECT VERSION()" {
                self.state.pause(PauseAt::ReadSetup).await;
                return Ok(scalar_execution(DbValue::Text("8.4.13".into())));
            }
            if sql.contains("@@SESSION.sql_notes") {
                return Ok(scalar_execution(DbValue::UInt(u64::from(mysql.strict))));
            }
            if sql.starts_with("SET SESSION transaction_read_only = ON") {
                return Ok(execution_start(Some(0)));
            }
            if sql == "SELECT CAST('sqarvo diagnostic probe' AS UNSIGNED)" {
                return Ok(scalar_execution(DbValue::UInt(0)));
            }
            if let Some(explained) = sql.strip_prefix("EXPLAIN FORMAT=TRADITIONAL ") {
                assert!(!self.state.read_only_transaction.load(Ordering::Relaxed));
                let expected = if explained.starts_with("UPDATE `main`.`things` SET") {
                    vec![DbValue::Int(2), DbValue::Int(1)]
                } else {
                    assert!(
                        explained.starts_with("INSERT INTO `main`.`things`")
                            || explained.starts_with("DELETE FROM `main`.`things`")
                    );
                    vec![DbValue::Int(1)]
                };
                assert_eq!(request.params, expected);
                return if mysql.write_grant {
                    Ok(execution_start(None))
                } else {
                    Err(Error::new(
                        ErrorCode::from_static("mysql.permission_denied"),
                        ErrorCategory::PermissionDenied,
                        "fixture denies the requested write",
                    ))
                };
            }
            if sql.starts_with("INSERT INTO `main`.`things`") {
                self.state.writes.fetch_add(1, Ordering::Relaxed);
                return Ok(execution_start(Some(1)));
            }
        }
        assert_eq!(request.sql.split_whitespace().next(), Some("SELECT"));
        if self.state.inspections.fetch_add(1, Ordering::Relaxed) == 0 {
            self.state.pause(PauseAt::Preflight).await;
        }
        Ok(execution_start(None))
    }

    fn dispatch_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        assert!(matches!(
            request.sql.split_whitespace().next(),
            Some("INSERT" | "UPDATE" | "DELETE")
        ));
        self.state.observe_dispatch(&self.state.writes);
        let state = Arc::clone(&self.state);
        Ok(Box::pin(async move {
            state.pause(PauseAt::DmlReply).await;
            Ok(execution_start(Some(1)))
        }))
    }

    async fn session_context(&self) -> Result<SessionContext> {
        assert!(self.state.postgres.is_some());
        Ok(SessionContext {
            default_catalog: self.database.clone(),
            catalog_kind: CatalogKind::Database,
            sql_mode: None,
            transaction_open: Some(self.state.begins.load(Ordering::Relaxed) > 0),
        })
    }

    async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
        if self.state.postgres.is_some() {
            assert_eq!(options.isolation, IsolationLevel::ReadCommitted);
        }
        self.state
            .read_only_transaction
            .store(options.read_only, Ordering::Relaxed);
        self.state.begins.fetch_add(1, Ordering::Relaxed);
        Ok(TransactionId::new())
    }

    fn dispatch_commit(&self, _: TransactionId) -> Result<CommandReply<()>> {
        self.state.observe_dispatch(&self.state.commits);
        let state = Arc::clone(&self.state);
        Ok(Box::pin(async move {
            state.pause(PauseAt::CommitReply).await;
            if state
                .postgres
                .is_some_and(|fixture| fixture.lose_commit_reply)
            {
                return Err(Error::new(
                    ErrorCode::TRANSPORT_FAILED,
                    ErrorCategory::Unavailable,
                    "injected lost commit reply",
                ));
            }
            Ok(())
        }))
    }

    async fn rollback_transaction(&self, _: &TransactionId) -> Result<()> {
        if self.state.retired.load(Ordering::Relaxed) {
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "fixture transport retired",
            ));
        }
        self.state.rollbacks.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct Fixture {
    access: AccessService,
    store: ProfileStore,
    profile: ConnectionProfile,
    state: Arc<DriverState>,
    config_dir: PathBuf,
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new(pause: PauseAt) -> Self {
        Self::with_properties(pause, &json!({}))
    }

    fn with_properties(pause: PauseAt, properties: &Value) -> Self {
        Self::with_driver(pause, properties, None, None)
    }

    fn mysql(pause: PauseAt, options: MysqlFixture) -> Self {
        Self::with_driver(pause, &json!({}), Some(options), None)
    }

    fn postgres(pause: PauseAt, options: PostgresFixture) -> Self {
        Self::with_driver(pause, &json!({}), None, Some(options))
    }

    fn with_driver(
        pause: PauseAt,
        properties: &Value,
        mysql: Option<MysqlFixture>,
        postgres: Option<PostgresFixture>,
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config_dir = directory.path().join("config");
        let paths = AppPaths::from_roots(
            config_dir.clone(),
            directory.path().join("data"),
            directory.path().join("run"),
        );
        let store = ProfileStore::new(&paths);
        let (driver, host, port, file_path) = if postgres.is_some() {
            ("postgresql", "127.0.0.1", 1, "")
        } else if mysql.is_some() {
            ("mysql", "127.0.0.1", 1, "")
        } else {
            ("sqlite", "synthetic.db", 0, "synthetic.db")
        };
        let profile = store
            .save(
                ConnectionProfile {
                    profile_id: Uuid::nil(),
                    revision: 0,
                    name: "fixture".into(),
                    file_path: file_path.into(),
                    params: ConnectionParams {
                        driver_id: DriverId::new(driver).unwrap(),
                        host: host.into(),
                        port,
                        database: postgres.map(|_| "profile_default".into()),
                        username: None,
                        credential_ref: None,
                        tls: TlsMode::Disabled,
                        tls_server_name: None,
                        properties: serde_json::from_value(properties.clone()).unwrap(),
                    },
                    display_name: None,
                    last_used: None,
                },
                None,
            )
            .unwrap();
        store
            .set_mcp_access(McpAccessPolicy {
                enabled: true,
                read_only: false,
            })
            .unwrap();
        let state = Arc::new(DriverState {
            pause,
            mysql,
            postgres,
            schema_oid: AtomicI64::new(30_001),
            profile_lock: config_dir.join("connections.json.lock"),
            ..DriverState::default()
        });
        let mut drivers = DriverRegistry::new();
        drivers
            .register(Arc::new(RecordingDriver {
                descriptor: DriverDescriptor {
                    id: profile.params.driver_id.clone(),
                    display_name: "Synthetic write recorder".into(),
                    version: "fixture".into(),
                    supported_databases: vec![],
                    capabilities: Capabilities {
                        transactions: true,
                        parameterized_statements: true,
                        ..Capabilities::default()
                    },
                },
                state: Arc::clone(&state),
            }))
            .unwrap();
        let sessions = Arc::new(SessionManager::with_credential_store(
            Arc::new(drivers),
            Arc::new(MemoryCredentialStore::new()),
        ));
        let settings = if postgres.is_some() {
            json!({"postgresql_write_profiles":{profile.profile_id.to_string():profile.revision}})
        } else if mysql.is_some() {
            json!({
                "query_limits":{"max_concurrency":if pause.stalls_sql() { 2 } else { 1 }, "timeout_ms":750},
                "mysql_write_profiles":{profile.profile_id.to_string():profile.revision},
            })
        } else {
            json!({})
        };
        let config = crate::config::parse(&settings.to_string())
            .unwrap()
            .validate()
            .unwrap();
        let access =
            AccessService::with_session_manager(Arc::new(config), sessions, store.clone()).unwrap();
        Self {
            access,
            store,
            profile,
            state,
            config_dir,
            directory,
        }
    }

    async fn write(&self, operation: OperationType) -> CallToolResult {
        self.write_with_token(operation, &CancellationToken::new())
            .await
    }

    async fn write_with_token(
        &self,
        operation: OperationType,
        token: &CancellationToken,
    ) -> CallToolResult {
        let mut plan = plan(operation);
        if self.state.postgres.is_some() {
            plan.schema = Some("fixture_schema".into());
        }
        let CallToolResponse::Complete(response) = execute_write(
            &self.access,
            self.profile.clone(),
            plan,
            WriteCall {
                audit: AuditWriter::open(self.directory.path(), RotationPolicy::default()).unwrap(),
                record: AuditRecord::new("synthetic", "write_fixture"),
                request_id: "synthetic".into(),
                started: Instant::now(),
            },
            token,
        )
        .await
        .unwrap() else {
            panic!("expected a completed tool response");
        };
        assert_eq!(self.access.session_manager().active_count().await, 0);
        response
    }
}

#[tokio::test]
#[ignore = "requires a disposable MySQL MCP write fixture with verified native eligibility"]
#[allow(clippy::too_many_lines)] // The test compares successive write outcomes on one shared policy.
async fn mysql_one_shot_writes_commit_only_controlled_changes() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let store = ProfileStore::new(&AppPaths::from_roots(
        home.join("config"),
        home.join("data"),
        home.join("run"),
    ));
    let credentials = Arc::new(MemoryCredentialStore::new());
    let reference = format!("sqarvo:conn/{}", Uuid::new_v4());
    credentials
        .set(
            &reference,
            &Secret::new(std::env::var("SQARVO_MCP_MYSQL_WRITER_PASSWORD").unwrap()),
        )
        .unwrap();
    let database = "d02_mcp_writes";
    let profile = store
        .save(
            ConnectionProfile {
                profile_id: Uuid::nil(),
                revision: 0,
                name: "fixture".into(),
                file_path: String::new(),
                params: ConnectionParams {
                    driver_id: DriverId::new("mysql").unwrap(),
                    host: "127.0.0.1".into(),
                    port: std::env::var("SQARVO_MCP_MYSQL_WRITER_PORT")
                        .unwrap()
                        .parse()
                        .unwrap(),
                    database: Some(database.to_owned()),
                    username: Some("d02_mcp_writer".into()),
                    credential_ref: Some(reference),
                    tls: TlsMode::Required,
                    tls_server_name: None,
                    properties: BTreeMap::default(),
                },
                display_name: None,
                last_used: None,
            },
            None,
        )
        .unwrap();
    store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only: false,
        })
        .unwrap();
    let sessions = Arc::new(SessionManager::with_credential_store(
        Arc::new(DriverRegistry::with_builtin_drivers()),
        credentials,
    ));
    let settings =
        json!({"mysql_write_profiles": {profile.profile_id.to_string(): profile.revision}});
    let access = AccessService::with_session_manager(
        Arc::new(
            crate::config::parse(&settings.to_string())
                .unwrap()
                .validate()
                .unwrap(),
        ),
        sessions,
        store,
    )
    .unwrap();
    let audit = AuditWriter::open(home, RotationPolicy::default()).unwrap();
    let read = |sql: &str| query::ExecuteReadonlyQueryParams {
        connection_alias: "fixture".into(),
        database: database.to_owned(),
        sql: sql.to_owned(),
    };
    let version = query::execute_readonly_query(&access, &read("SELECT VERSION()"))
        .await
        .unwrap();
    let expected = std::env::var("SQARVO_MCP_MYSQL_VERSION").unwrap();
    assert_eq!(version.output.rows, vec![vec![json!(&expected)]]);
    let changes = [
        (
            "insert",
            json!({"rows":[{"id": 1, "qty": 3}]}),
            true,
            json!([[1, 3], [99, 7]]),
        ),
        (
            "insert",
            json!({"rows":[{"id": 2, "qty": 300}]}),
            false,
            json!([[1, 3], [99, 7]]),
        ),
        (
            "update",
            json!({"changes":{"qty":4},"conditions":[{"column":"id","operator":"eq","value":1}]}),
            true,
            json!([[1, 4], [99, 7]]),
        ),
        (
            "delete",
            json!({"conditions":[{"column":"id","operator":"eq","value":1}]}),
            true,
            json!([[99, 7]]),
        ),
    ];
    for (operation, args, should_commit, expected_rows) in changes {
        let mut input = json!({"operation":operation,"connection_alias":"fixture","database":database,"table":"orders"});
        input
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let request_id = Uuid::new_v4().to_string();
        let CallToolResponse::Complete(response) = execute_write(
            &access,
            profile.clone(),
            WritePlan::decode(input, None).unwrap(),
            WriteCall {
                audit: audit.clone(),
                record: AuditRecord::new(request_id.clone(), "native_mysql_write"),
                request_id,
                started: Instant::now(),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap() else {
            panic!("expected a completed native write reply");
        };
        assert_eq!(
            response.is_error.unwrap_or(false),
            !should_commit,
            "{operation}: {response:?}"
        );
        assert_eq!(
            response.structured_content.unwrap()["transaction_state"],
            if should_commit {
                "committed"
            } else {
                "rolled_back"
            },
            "{operation}"
        );
        let observed =
            query::execute_readonly_query(&access, &read("SELECT id, qty FROM orders ORDER BY id"))
                .await
                .unwrap();
        assert_eq!(json!(observed.output.rows), expected_rows, "{operation}");
    }
    access.close_all().await;
    assert_eq!(access.session_manager().active_count().await, 0);
}

#[tokio::test]
async fn mysql_writes_require_strict_mode_and_clean_diagnostics() {
    let denied = Fixture::mysql(
        PauseAt::Never,
        MysqlFixture {
            strict: false,
            ..MysqlFixture::default()
        },
    );
    let response = denied
        .write(OperationType::Insert)
        .await
        .structured_content
        .unwrap();
    assert_eq!(
        response["error"]["code"], "capability.unsupported",
        "{response}"
    );
    assert_eq!(denied.state.begins.load(Ordering::Relaxed), 0);
    assert_eq!(denied.state.writes.load(Ordering::Relaxed), 0);

    let wiped = Fixture::mysql(
        PauseAt::Never,
        MysqlFixture {
            diagnostics_visible: false,
            ..MysqlFixture::default()
        },
    );
    let response = wiped
        .write(OperationType::Insert)
        .await
        .structured_content
        .unwrap();
    assert_eq!(
        response["error"]["code"], "capability.unsupported",
        "{response}"
    );
    assert_eq!(response["transaction_state"], "rolled_back", "{response}");
    assert_eq!(wiped.state.writes.load(Ordering::Relaxed), 0);
    assert_eq!(wiped.state.commits.load(Ordering::Relaxed), 0);

    for (diagnostics, expected_state) in [
        (Some(0), "committed"),
        (Some(1), "rolled_back"),
        (None, "rolled_back"),
    ] {
        let fixture = Fixture::mysql(
            PauseAt::Never,
            MysqlFixture {
                diagnostics,
                ..MysqlFixture::default()
            },
        );
        let response = fixture
            .write(OperationType::Insert)
            .await
            .structured_content
            .unwrap();
        assert_eq!(response["transaction_state"], expected_state, "{response}");
        assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 1);
        assert_eq!(
            fixture.state.commits.load(Ordering::Relaxed),
            usize::from(diagnostics == Some(0))
        );
        assert_eq!(
            fixture.state.rollbacks.load(Ordering::Relaxed),
            usize::from(diagnostics != Some(0))
        );
    }
}

#[tokio::test]
async fn mysql_diagnostics_reject_the_explicit_transaction_statement() {
    let fixture = Fixture::mysql(
        PauseAt::Never,
        MysqlFixture {
            diagnostics: Some(1),
            ..MysqlFixture::default()
        },
    );
    let queries = Arc::clone(fixture.access.queries());
    let (error, affected) = fixture
        .access
        .run_write("fixture", OperationType::Insert, |handle| async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let transaction = write_transaction::begin(&handle, false, deadline, pending()).await?;
            let plan = plan(OperationType::Insert);
            let statement = write_transaction::prepare(&handle, &plan)?;
            let mut affected = None;
            let result = write_transaction::execute_statement(
                &handle,
                &queries,
                &plan,
                statement,
                deadline,
                std::pin::pin!(pending()),
                async |_, _, _| Ok(Some(1)),
                &mut affected,
            )
            .await;
            handle
                .rollback_isolated_transaction(&transaction.transaction_id)
                .await?;
            Ok((result.unwrap_err(), affected))
        })
        .await
        .unwrap();
    assert_eq!(error.code(), ErrorCode::MCP_INVALID_ARGUMENT);
    assert_eq!(affected, Some(1));
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn mysql_diagnostic_deadline_prevents_commit_after_dml_acknowledgement() {
    let fixture = Fixture::mysql(PauseAt::DiagnosticsReply, MysqlFixture::default());
    let (response, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            fixture.write(OperationType::Insert),
            fixture.state.paused.notified()
        )
    })
    .await
    .unwrap();
    let payload = response.structured_content.unwrap();
    assert_eq!(payload["error"]["code"], "mcp.query_timeout", "{payload}");
    assert_eq!(payload["transaction_state"], "rolled_back", "{payload}");
    assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn mysql_write_previews_require_native_permissions_and_diagnostics() {
    for operation in [
        OperationType::Insert,
        OperationType::Update,
        OperationType::Delete,
    ] {
        for (write_grant, diagnostics_visible) in [(false, true), (true, false), (true, true)] {
            let fixture = Fixture::mysql(
                PauseAt::Never,
                MysqlFixture {
                    diagnostics_visible,
                    write_grant,
                    ..MysqlFixture::default()
                },
            );
            let CallToolResponse::Complete(response) = preview(
                &fixture.access,
                fixture.profile.clone(),
                plan(operation),
                WriteCall {
                    audit: AuditWriter::open(fixture.directory.path(), RotationPolicy::default())
                        .unwrap(),
                    record: AuditRecord::new("synthetic", "preview_fixture"),
                    request_id: "synthetic".into(),
                    started: Instant::now(),
                },
                true,
                &CancellationToken::new(),
            )
            .await
            .unwrap() else {
                panic!("expected a completed preview")
            };
            let contents = response.structured_content.unwrap();
            if write_grant {
                assert_eq!(contents["can_execute"], diagnostics_visible, "{contents}");
            } else {
                assert_eq!(
                    contents["error"]["code"], "mysql.permission_denied",
                    "{contents}"
                );
            }
            assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 0);
            assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
            assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
        }
    }
}

#[tokio::test]
async fn mysql_unpublished_read_keeps_its_quota_during_background_close() {
    for cancel_setup in [true, false] {
        let fixture = Fixture::mysql(PauseAt::ReadSetup, MysqlFixture::default());
        let token = CancellationToken::new();
        let cancel = || token.cancelled();
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                fixture
                    .access
                    .run_plan("fixture", "", &cancel, |_, _| async { Ok(()) }),
                async {
                    fixture.state.paused.notified().await;
                    if cancel_setup {
                        token.cancel();
                    }
                }
            )
        })
        .await
        .unwrap();
        let expected = if cancel_setup {
            ErrorCode::QUERY_CANCELLED
        } else {
            ErrorCode::MCP_QUERY_TIMEOUT
        };
        assert_eq!(result.unwrap_err().code(), expected);
        timeout(
            Duration::from_secs(2),
            fixture.state.close_entered.notified(),
        )
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_millis(50), fixture.access.acquire_permit())
                .await
                .is_err()
        );
        if cancel_setup {
            fixture.state.close_resume.notify_one();
        }
        let _permit = timeout(Duration::from_secs(8), fixture.access.acquire_permit())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fixture.state.aborts.load(Ordering::Relaxed),
            usize::from(!cancel_setup)
        );
        assert_eq!(fixture.access.session_manager().active_count().await, 0);
    }
}

fn plan(operation: OperationType) -> WritePlan {
    let mut request = json!({
        "operation": label(operation), "connection_alias": "fixture",
        "database": "main", "table": "things"
    });
    match operation {
        OperationType::Insert => request["rows"] = json!([{"id": 1}]),
        OperationType::Update => request["changes"] = json!({"id": 2}),
        OperationType::Delete => {}
        _ => unreachable!(),
    }
    if operation != OperationType::Insert {
        request["conditions"] = json!([{"column": "id", "operator": "eq", "value": 1}]);
    }
    WritePlan::decode(request, Some(operation)).unwrap()
}

fn sql_params(alias: &str) -> query::ExecuteReadonlyQueryParams {
    query::ExecuteReadonlyQueryParams {
        connection_alias: alias.to_owned(),
        database: String::new(),
        sql: "SELECT 1".into(),
    }
}

async fn interrupt_pending_sql(fixture: &Fixture, pause: PauseAt) {
    let access = &fixture.access;
    let params = sql_params("fixture");
    match pause {
        PauseAt::SqlExecute => {
            let token = CancellationToken::new();
            let cancel = || token.cancelled();
            let (response, ()) = timeout(Duration::from_secs(2), async {
                tokio::join!(
                    query::execute_readonly_query_with_cancel(access, &params, &cancel),
                    async {
                        fixture.state.paused.notified().await;
                        token.cancel();
                    }
                )
            })
            .await
            .unwrap();
            assert_eq!(response.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
        }
        PauseAt::SqlFetch => {
            let request = query::execute_readonly_query(access, &params);
            tokio::select! {
                result = request => panic!("fetch must still be pending: {result:?}"),
                result = timeout(Duration::from_secs(2), fixture.state.paused.notified()) => result.unwrap(),
            }
            // The select drops the unfinished request, as a disconnected caller would.
        }
        PauseAt::SqlClose => {
            let params = explain::ExplainQueryParams {
                connection_alias: "fixture".into(),
                database: String::new(),
                sql: "SELECT 1".into(),
            };
            let response = timeout(
                Duration::from_secs(2),
                explain::explain_query(access, &params),
            )
            .await
            .unwrap();
            assert_eq!(response.unwrap_err().code(), ErrorCode::MCP_QUERY_TIMEOUT);
        }
        _ => unreachable!("each case must stall a SQL phase"),
    }
}

#[tokio::test]
async fn stalled_query_and_plan_cleanup_keep_quota_and_isolate_other_sessions() {
    for pause in [PauseAt::SqlExecute, PauseAt::SqlFetch, PauseAt::SqlClose] {
        let fixture = Fixture::mysql(pause, MysqlFixture::default());
        let mut other = fixture.profile.clone();
        other.profile_id = Uuid::nil();
        other.revision = 0;
        other.name = "other".into();
        other.params.port = 2;
        fixture.store.save(other, None).unwrap();
        let access = &fixture.access;
        let other_id = access
            .run(
                "other",
                |handle| async move { Ok(handle.summary().session_id) },
            )
            .await
            .unwrap();

        interrupt_pending_sql(&fixture, pause).await;
        timeout(
            Duration::from_secs(1),
            fixture.state.cancel_entered.notified(),
        )
        .await
        .unwrap();
        assert_eq!(access.queries().active(), 1);
        let spare = access.acquire_permit().await.unwrap();
        assert!(
            timeout(Duration::from_millis(50), access.acquire_permit())
                .await
                .is_err()
        );
        drop(spare);

        let other_result = timeout(
            Duration::from_secs(1),
            query::execute_readonly_query(access, &sql_params("other")),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(other_result.output.rows, vec![vec![json!(1)]]);
        assert_eq!(
            access
                .run(
                    "other",
                    |handle| async move { Ok(handle.summary().session_id) }
                )
                .await
                .unwrap(),
            other_id
        );
        // The stuck cancel or cursor close must yield to physical session cleanup.
        timeout(
            Duration::from_secs(7),
            fixture.state.close_entered.notified(),
        )
        .await
        .unwrap();
        assert_eq!(access.queries().active(), 1);
        fixture.state.close_resume.notify_one();
        let spare = access.acquire_permit().await.unwrap();
        let cleaned = timeout(Duration::from_secs(2), access.acquire_permit())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(access.queries().active(), 0);
        assert_eq!(access.session_manager().active_count().await, 1);
        drop((spare, cleaned));
        let reopened = query::execute_readonly_query(access, &sql_params("fixture"))
            .await
            .unwrap();
        assert_eq!(reopened.output.rows, vec![vec![json!(1)]]);
        access.close_all().await;
    }
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Deleted,
    UuidAliasReplacement,
    NewRevision,
    ReplacedTargetAtSameRevision,
    Disabled,
    ReadOnly,
    Invalid,
}

impl Change {
    fn apply(self, fixture: &Fixture) -> ErrorCode {
        let store = &fixture.store;
        let original = &fixture.profile;
        match self {
            Self::Deleted | Self::UuidAliasReplacement => {
                store
                    .delete(original.profile_id, original.revision)
                    .unwrap();
                if matches!(self, Self::UuidAliasReplacement) {
                    let mut draft = original.clone();
                    draft.profile_id = Uuid::nil();
                    draft.name = original.profile_id.to_string();
                    let replacement = store.save(draft, None).unwrap();
                    assert_ne!(replacement.profile_id, original.profile_id);
                    assert_eq!(replacement.revision, original.revision);
                }
            }
            Self::NewRevision => {
                store
                    .save(original.clone(), Some(original.revision))
                    .unwrap();
            }
            Self::ReplacedTargetAtSameRevision => {
                let mut document = store.snapshot().unwrap();
                let profile = &mut document.profiles[0];
                profile.params.host = "synthetic-replacement.db".into();
                profile.file_path.clone_from(&profile.params.host);
                fs::write(
                    fixture.config_dir.join("connections.json"),
                    serde_json::to_vec(&document).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    store.get(original.profile_id).unwrap().revision,
                    original.revision
                );
            }
            Self::Disabled | Self::ReadOnly => {
                store
                    .set_mcp_access(McpAccessPolicy {
                        enabled: matches!(self, Self::ReadOnly),
                        read_only: true,
                    })
                    .unwrap();
                return ErrorCode::MCP_CONNECTION_DENIED;
            }
            Self::Invalid => {
                let mut document = store.snapshot().unwrap();
                document.profiles.push(original.clone());
                fs::write(
                    fixture.config_dir.join("connections.json"),
                    serde_json::to_vec(&document).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    store.snapshot().unwrap_err().code(),
                    ErrorCode::PROFILE_INVALID
                );
                return ErrorCode::MCP_CONNECTION_DENIED;
            }
        }
        ErrorCode::PROFILE_REVISION_CONFLICT
    }
}

#[tokio::test]
async fn uuid_name_replacement_during_connect_never_starts_the_write_transaction() {
    let fixture = Fixture::new(PauseAt::Connect);
    let mutate = async {
        fixture.state.paused.notified().await;
        let code = Change::UuidAliasReplacement.apply(&fixture);
        fixture.state.resume.notify_one();
        code
    };
    let (response, code) = timeout(Duration::from_secs(5), async {
        tokio::join!(fixture.write(OperationType::Insert), mutate)
    })
    .await
    .unwrap();
    assert_eq!(response.is_error, Some(true));
    assert_eq!(
        response.structured_content.unwrap()["error"]["code"],
        code.as_str()
    );
    assert_eq!(fixture.state.begins.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn profile_changes_during_preflight_dispatch_zero_unauthorized_writes() {
    for operation in [
        OperationType::Insert,
        OperationType::Update,
        OperationType::Delete,
    ] {
        for change in [
            Change::Deleted,
            Change::UuidAliasReplacement,
            Change::NewRevision,
            Change::ReplacedTargetAtSameRevision,
            Change::Disabled,
            Change::ReadOnly,
            Change::Invalid,
        ] {
            let fixture = Fixture::new(PauseAt::Preflight);
            let mutate = async {
                fixture.state.paused.notified().await;
                let code = change.apply(&fixture);
                fixture.state.resume.notify_one();
                code
            };
            let (response, code) = timeout(Duration::from_secs(5), async {
                tokio::join!(fixture.write(operation), mutate)
            })
            .await
            .unwrap_or_else(|_| panic!("preflight was not reached for {operation:?}, {change:?}"));
            let payload = response.structured_content.unwrap();
            assert_eq!(response.is_error, Some(true), "{operation:?}, {change:?}");
            assert_eq!(payload["error"]["code"], code.as_str(), "{payload}");
            assert_eq!(payload["transaction_state"], "rolled_back");
            assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 0);
            assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
            assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
        }
    }
}

#[tokio::test]
async fn read_only_connection_dispatches_zero_dml_even_with_global_write_access() {
    let fixture = Fixture::with_properties(PauseAt::Never, &json!({"read_only": " TRUE "}));
    let response = fixture.write(OperationType::Insert).await;
    assert_eq!(response.is_error, Some(true));
    let payload = response.structured_content.unwrap();
    assert_eq!(payload["error"]["code"], "sqlite.read_only");
    assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn active_profiles_dispatch_once_and_hold_the_profile_lock_at_dml_and_commit() {
    for operation in [
        OperationType::Insert,
        OperationType::Update,
        OperationType::Delete,
    ] {
        let fixture = Fixture::new(PauseAt::Never);
        let result = fixture.write(operation).await;
        let payload = result.structured_content.unwrap();
        assert_ne!(result.is_error, Some(true), "{payload}");
        assert_eq!(payload["transaction_state"], "committed");
        assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.state.unguarded.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn revocation_after_dml_blocks_commit_and_rolls_back() {
    let fixture = Fixture::new(PauseAt::Never);
    let guard = fixture.access.shared_guard();
    let profile = fixture.profile.clone();
    let store = fixture.store.clone();
    let queries = Arc::clone(fixture.access.queries());
    let op = OperationType::Update;
    let outcome = fixture
        .access
        .run_write("fixture", op, move |handle| async move {
            Ok(write_transaction::execute_inner(
                &handle,
                &queries,
                &plan(op),
                Duration::from_secs(5),
                pending(),
                async |_, _, _, _| Ok(Some(1)),
                async |_| {
                    tokio::task::spawn_blocking(move || {
                        store.set_mcp_access(McpAccessPolicy::default())
                    })
                    .await
                    .unwrap()?;
                    Ok(())
                },
                || Some(guard.lock_one_shot_write(&profile, op)),
            )
            .await)
        })
        .await
        .unwrap();
    assert!(
        matches!(outcome, TransactionOutcome::RolledBack { affected: Some(1), error }
        if error.code() == ErrorCode::MCP_CONNECTION_DENIED)
    );
    assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.unguarded.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn revocation_persists_while_dml_reply_is_pending_then_refuses_commit() {
    let fixture = Fixture::new(PauseAt::DmlReply);
    let result = revoke_while_reply_is_pending(&fixture, 0).await;
    let payload = result.structured_content.unwrap();
    assert_eq!(result.is_error, Some(true), "{payload}");
    assert_eq!(payload["error"]["code"], "mcp.connection_denied");
    assert_eq!(payload["transaction_state"], "rolled_back");
    assert_eq!(payload["affected_rows"], 1);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn policy_update_persists_while_commit_reply_is_pending() {
    let fixture = Fixture::new(PauseAt::CommitReply);
    let result = revoke_while_reply_is_pending(&fixture, 1).await;
    let payload = result.structured_content.unwrap();
    assert_ne!(result.is_error, Some(true), "{payload}");
    assert_eq!(payload["transaction_state"], "committed");
    assert_eq!(payload["affected_rows"], 1);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 0);
}

async fn revoke_while_reply_is_pending(
    fixture: &Fixture,
    dispatched_commits: usize,
) -> CallToolResult {
    let revoke = async {
        fixture.state.paused.notified().await;
        assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 1);
        assert_eq!(
            fixture.state.commits.load(Ordering::Relaxed),
            dispatched_commits
        );
        assert_eq!(fixture.state.unguarded.load(Ordering::Relaxed), 0);
        let store = fixture.store.clone();
        let elapsed = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let revoked = McpAccessPolicy::default();
            store
                .set_mcp_access(revoked)
                .expect("policy update must persist before acknowledgement");
            assert_eq!(store.get_mcp_access().unwrap(), revoked);
            started.elapsed()
        })
        .await
        .unwrap();
        assert!(
            elapsed < Duration::from_secs(2),
            "policy update took {elapsed:?}"
        );
        eprintln!(
            "policy update persisted in {elapsed:?} with {dispatched_commits} commits enqueued and the driver reply withheld"
        );
        fixture.state.resume.notify_one();
    };
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(fixture.write(OperationType::Insert), revoke)
    })
    .await
    .expect("the write and policy update must finish");
    result
}

#[tokio::test]
async fn postgres_one_shot_rechecks_revoke_at_both_dispatch_boundaries() {
    let fixture = Fixture::postgres(PauseAt::Preflight, PostgresFixture::default());
    let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(fixture.write(OperationType::Insert), async {
            fixture.state.paused.notified().await;
            fixture
                .store
                .set_mcp_access(McpAccessPolicy::default())
                .unwrap();
            fixture.state.resume.notify_one();
        })
    })
    .await
    .unwrap();
    assert_eq!(
        response.structured_content.unwrap()["transaction_state"],
        "rolled_back"
    );
    assert_eq!(fixture.state.writes.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);

    let fixture = Fixture::postgres(PauseAt::DmlReply, PostgresFixture::default());
    let response = revoke_while_reply_is_pending(&fixture, 0)
        .await
        .structured_content
        .unwrap();
    assert_eq!(response["error"]["code"], "mcp.connection_denied");
    assert_eq!(response["transaction_state"], "rolled_back");
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.closes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn postgres_one_shot_cancel_and_lost_commit_allow_no_replay() {
    let fixture = Fixture::postgres(PauseAt::DmlReply, PostgresFixture::default());
    let token = CancellationToken::new();
    let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            fixture.write_with_token(OperationType::Insert, &token),
            async {
                fixture.state.paused.notified().await;
                token.cancel();
            }
        )
    })
    .await
    .unwrap();
    let payload = response.structured_content.unwrap();
    assert_eq!(payload["error"]["code"], "query.cancelled");
    assert_eq!(payload["transaction_state"], "rolled_back");
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.state.closes.load(Ordering::Relaxed), 1);

    let fixture = Fixture::postgres(
        PauseAt::CommitReply,
        PostgresFixture {
            lose_commit_reply: true,
        },
    );
    let response = revoke_while_reply_is_pending(&fixture, 1)
        .await
        .structured_content
        .unwrap();
    assert_eq!(response["transaction_state"], "commit_unknown");
    assert_eq!(response["error"]["retryable"], false);
    assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 0);
    assert!(fixture.state.retired.load(Ordering::Relaxed));
    assert_eq!(fixture.state.closes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn postgres_pinned_schema_rejects_a_replacement_before_any_further_dml() {
    for preceding_writes in [0, 1] {
        let fixture = Fixture::postgres(PauseAt::Never, PostgresFixture::default());
        let driver = Arc::clone(&fixture.state);
        let queries = Arc::clone(fixture.access.queries());
        let guard = fixture.access.shared_guard();
        let profile = fixture.profile.clone();
        let op = OperationType::Insert;
        fixture
            .access
            .run_write_on_profile(
                profile.clone(),
                Some("main".into()),
                op,
                &CancellationToken::new(),
                move |handle| async move {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                    let tx = write_transaction::begin(&handle, false, deadline, pending())
                        .await?
                        .transaction_id;
                    let schema = "fixture_schema";
                    let bound = postgresql_write::bind_schema(
                        &handle,
                        "main",
                        schema,
                        QueryId::new(),
                        deadline,
                    )
                    .await?;
                    let mut plan = plan(op);
                    plan.schema = Some(schema.into());
                    let execute = async || {
                        let statement =
                            write_transaction::select_statement(&handle, &plan, Some(bound))?;
                        write_transaction::execute_statement_inner(
                            &handle,
                            &queries,
                            &plan,
                            statement,
                            deadline,
                            std::pin::pin!(pending()),
                            async |_, _, _, native_rows| Ok(native_rows),
                            &mut None,
                            Some((tx, guard.lock_one_shot_write(&profile, op))),
                        )
                        .await
                    };
                    for _ in 0..preceding_writes {
                        assert_eq!(execute().await?, 1);
                    }
                    driver.schema_oid.store(30_003, Ordering::Relaxed);
                    let error = execute().await.unwrap_err();
                    assert_eq!(error.code(), ErrorCode::MCP_INVALID_ARGUMENT);
                    assert!(error.message().contains("schema no longer matches"));
                    handle.rollback_isolated_transaction(&tx).await
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fixture.state.writes.load(Ordering::Relaxed),
            preceding_writes
        );
        assert_eq!(fixture.state.commits.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.state.rollbacks.load(Ordering::Relaxed), 1);
    }
}
