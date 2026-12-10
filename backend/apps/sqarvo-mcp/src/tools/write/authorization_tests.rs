//! One-shot authorization tests with synthetic profiles and a database-free driver.

use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sqarvo_common::{SessionId, TransactionId};
use sqarvo_connection::SessionManager;
use sqarvo_driver_api::driver::CommandReply;
use sqarvo_driver_api::{
    Capabilities, Cell, ConnectionParams, ConnectionTestReport, Driver, DriverDescriptor, DriverId,
    DriverSession, ExecuteRequest, ExecutionStart, ParameterizedExecuteRequest, ResultBatch,
    Secret, StatementSummary, TransactionOptions, WriteDialect,
};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::file_lock::{LockMode, try_lock};
use sqarvo_local_store::{AppPaths, McpAccessPolicy, MemoryCredentialStore, ProfileStore};
use tokio::sync::Notify;
use tokio::time::timeout;
use uuid::Uuid;

use super::*;
use crate::audit::RotationPolicy;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PauseAt {
    Connect,
    Preflight,
    DmlReply,
    CommitReply,
    Never,
}

struct DriverState {
    pause: PauseAt,
    paused: Notify,
    resume: Notify,
    profile_lock: PathBuf,
    begins: AtomicUsize,
    inspections: AtomicUsize,
    writes: AtomicUsize,
    commits: AtomicUsize,
    rollbacks: AtomicUsize,
    unguarded: AtomicUsize,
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
        _: &ConnectionParams,
        _: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        self.state.pause(PauseAt::Connect).await;
        Ok(Box::new(RecordingSession {
            id: SessionId::new(),
            state: Arc::clone(&self.state),
        }))
    }
}

struct RecordingSession {
    id: SessionId,
    state: Arc<DriverState>,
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

#[async_trait]
impl DriverSession for RecordingSession {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn execute(&self, _: ExecuteRequest) -> Result<ExecutionStart> {
        unreachable!("the fixture only accepts parameterized statements")
    }

    async fn fetch(&self, _: &QueryId, _: u32, _: Option<&str>, _: u32) -> Result<ResultBatch> {
        unreachable!("synthetic preflight results contain exactly one row")
    }

    async fn cancel(&self, _: &QueryId) -> Result<()> {
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }

    fn write_dialect(&self) -> Option<WriteDialect> {
        Some(WriteDialect::Sqlite)
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        Some(format!("\"{}\"", name.replace('"', "\"\"")))
    }

    async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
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

    async fn begin_transaction(&self, _: TransactionOptions) -> Result<TransactionId> {
        self.state.begins.fetch_add(1, Ordering::Relaxed);
        Ok(TransactionId::new())
    }

    fn dispatch_commit(&self, _: TransactionId) -> Result<CommandReply<()>> {
        self.state.observe_dispatch(&self.state.commits);
        let state = Arc::clone(&self.state);
        Ok(Box::pin(async move {
            state.pause(PauseAt::CommitReply).await;
            Ok(())
        }))
    }

    async fn rollback_transaction(&self, _: &TransactionId) -> Result<()> {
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
        let directory = tempfile::tempdir().unwrap();
        let config_dir = directory.path().join("config");
        let paths = AppPaths::from_roots(
            config_dir.clone(),
            directory.path().join("data"),
            directory.path().join("run"),
        );
        let store = ProfileStore::new(&paths);
        let config = crate::config::parse(
            &json!({"connections": [{
                "alias": "fixture", "driver_id": "sqlite", "port": 0,
                "host": "synthetic.db", "properties": properties, "enabled": true,
            }]})
            .to_string(),
        )
        .unwrap()
        .validate()
        .unwrap();
        let params = config.connections()["fixture"]
            .to_connection_params()
            .unwrap();
        let profile = store
            .save(
                ConnectionProfile {
                    profile_id: Uuid::nil(),
                    revision: 0,
                    name: "fixture".into(),
                    file_path: params.host.clone(),
                    params,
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
            paused: Notify::new(),
            resume: Notify::new(),
            profile_lock: config_dir.join("connections.json.lock"),
            begins: AtomicUsize::new(0),
            inspections: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            commits: AtomicUsize::new(0),
            rollbacks: AtomicUsize::new(0),
            unguarded: AtomicUsize::new(0),
        });
        let mut drivers = DriverRegistry::new();
        drivers
            .register(Arc::new(RecordingDriver {
                descriptor: DriverDescriptor {
                    id: DriverId::new("sqlite").unwrap(),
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
        let token = CancellationToken::new();
        let CallToolResponse::Complete(response) = execute_write(
            &self.access,
            self.profile.clone(),
            plan(operation),
            WriteCall {
                audit: AuditWriter::open(self.directory.path(), RotationPolicy::default()).unwrap(),
                record: AuditRecord::new("synthetic", "write_fixture"),
                request_id: "synthetic".into(),
                started: Instant::now(),
            },
            &token,
        )
        .await
        .unwrap() else {
            panic!("expected a completed tool response");
        };
        assert_eq!(self.access.session_manager().active_count().await, 0);
        response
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
                async |_, _, _| Ok(Some(1)),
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
