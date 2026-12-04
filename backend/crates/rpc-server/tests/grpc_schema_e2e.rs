//! Authenticated `SchemaService` against real SQLite and optional isolated MariaDB.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use http::Uri;
use hyper_util::rt::TokioIo;
use sqarvo_connection::SessionManager;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{
    AppPaths, AuthToken, MemoryCredentialStore, ProfileStore, read_endpoint_file,
};
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::auth::TOKEN_METADATA_KEY;
use sqarvo_rpc_server::proto::common::v1::Empty;
use sqarvo_rpc_server::proto::services::v1::{
    self as p, connection_profile_service_client::ConnectionProfileServiceClient,
    connection_service_client::ConnectionServiceClient, query_service_client::QueryServiceClient,
    schema_service_client::SchemaServiceClient, system_service_client::SystemServiceClient,
};
use sqarvo_rpc_server::{LocalListener, Services, serve};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tonic::service::{Interceptor, interceptor::InterceptedService};
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
use tower::service_fn;
use uuid::Uuid;

#[derive(Clone)]
struct LocalAuth(tonic::metadata::AsciiMetadataValue);

impl Interceptor for LocalAuth {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        request
            .metadata_mut()
            .insert(TOKEN_METADATA_KEY, self.0.clone());
        Ok(request)
    }
}

struct Client {
    channel: Channel,
    auth: LocalAuth,
}

impl Client {
    async fn connect(socket: PathBuf, token: &str) -> Self {
        let channel =
            Endpoint::from_static("http://[::]:50051")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let socket = socket.clone();
                    async move {
                        Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(socket).await?))
                    }
                }))
                .await
                .unwrap();
        Self {
            channel,
            auth: LocalAuth(token.parse().unwrap()),
        }
    }

    fn schema(&self) -> SchemaServiceClient<InterceptedService<Channel, LocalAuth>> {
        SchemaServiceClient::with_interceptor(self.channel.clone(), self.auth.clone())
    }

    async fn profile(&self, name: &str, params: p::ConnectionParams) -> p::ConnectionProfile {
        let mut service = ConnectionProfileServiceClient::with_interceptor(
            self.channel.clone(),
            self.auth.clone(),
        );
        service
            .save_profile(p::SaveProfileRequest {
                profile: Some(p::ConnectionProfile {
                    name: name.to_owned(),
                    params: Some(params),
                    ..Default::default()
                }),
                expected_revision: None,
            })
            .await
            .unwrap()
            .into_inner()
    }

    async fn session(&self, profile: &p::ConnectionProfile) -> String {
        self.open(profile, Some(profile.revision))
            .await
            .unwrap()
            .session_id
    }

    async fn open(
        &self,
        profile: &p::ConnectionProfile,
        revision: Option<u64>,
    ) -> Result<p::ConnectResponse, Status> {
        let mut service =
            ConnectionServiceClient::with_interceptor(self.channel.clone(), self.auth.clone());
        service
            .connect(p::ConnectRequest {
                params: profile.params.clone(),
                display_name: profile.name.clone(),
                schema_binding: revision.map(|profile_revision| p::SchemaSessionBinding {
                    profile_id: profile.profile_id.clone(),
                    profile_revision,
                    purpose: p::SchemaSessionPurpose::Structure as i32,
                }),
            })
            .await
            .map(tonic::Response::into_inner)
    }

    async fn snapshot(
        &self,
        session: &str,
        namespace: &str,
        name: &str,
    ) -> p::ReadSnapshotResponse {
        self.schema()
            .read_snapshot(p::ReadSnapshotRequest {
                session_id: session.to_owned(),
                target: Some(target(namespace, name)),
            })
            .await
            .unwrap()
            .into_inner()
    }

    async fn preview(
        &self,
        session: &str,
        draft: &str,
        steps: Vec<p::SchemaDraftStep>,
    ) -> p::PreviewPlanResponse {
        self.schema()
            .preview_plan(p::PreviewPlanRequest {
                session_id: session.to_owned(),
                draft_id: draft.to_owned(),
                revision: 1,
                steps,
            })
            .await
            .unwrap()
            .into_inner()
    }

    async fn apply(
        &self,
        session: &str,
        preview: &p::PreviewPlanResponse,
    ) -> Result<p::SchemaOperation, Status> {
        self.schema()
            .apply_plan(p::ApplyPlanRequest {
                session_id: session.to_owned(),
                plan_id: preview.plan_id.clone(),
                operation_id: preview.operation_id.clone(),
                revision: preview.revision,
            })
            .await
            .map(tonic::Response::into_inner)
    }
}

fn target(namespace: &str, name: &str) -> p::SchemaTarget {
    p::SchemaTarget {
        catalog: namespace.to_owned(),
        schema: None,
        kind: p::SchemaObjectKind::Table as i32,
        name: name.to_owned(),
    }
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn column(name: &str) -> p::SchemaDraftColumn {
    p::SchemaDraftColumn {
        name: name.to_owned(),
        r#type: p::SchemaType::Integer as i32,
        ..Default::default()
    }
}

fn create(snapshot: &p::ReadSnapshotResponse) -> p::SchemaDraftStep {
    p::SchemaDraftStep {
        snapshot_id: snapshot.snapshot_id.clone(),
        action: Some(p::schema_draft_step::Action::CreateTable(
            p::SchemaCreateTable {
                columns: vec![column("id")],
                primary_key: vec!["id".into()],
                unique_constraints: Vec::new(),
            },
        )),
    }
}

fn add(snapshot: &p::ReadSnapshotResponse, name: &str) -> p::SchemaDraftStep {
    p::SchemaDraftStep {
        snapshot_id: snapshot.snapshot_id.clone(),
        action: Some(p::schema_draft_step::Action::AddColumn(
            p::SchemaDraftColumn {
                nullable: true,
                ..column(name)
            },
        )),
    }
}

fn assert_code(status: &Status, expected: &str) {
    assert_eq!(
        status
            .metadata()
            .get("sqarvo-error-code")
            .unwrap()
            .to_str()
            .unwrap(),
        expected,
        "{status}"
    );
}

async fn sqlite_service(
    root: &Path,
) -> (
    Client,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<sqarvo_common::Result<()>>,
) {
    let paths = AppPaths::from_roots(root.join("config"), root.join("data"), root.join("run"));
    paths.ensure_dirs().unwrap();
    let registry = Arc::new(DriverRegistry::with_builtin_drivers());
    let token = AuthToken::generate();
    let services = Services::new(
        Arc::new(SessionManager::new(registry.clone())),
        registry,
        Arc::new(QueryRegistry::new(QueryLimits::default())),
        Arc::new(MemoryCredentialStore::new()),
    )
    .with_profile_store(ProfileStore::new(&paths))
    .with_schema_storage(&paths);
    let socket = paths.socket_path();
    let listener = LocalListener::bind_unix(&socket).unwrap();
    let (stop, shutdown) = oneshot::channel();
    let worker = tokio::spawn(serve(listener, token.clone(), services, async move {
        let _ = shutdown.await;
    }));
    (Client::connect(socket, token.expose()).await, stop, worker)
}

#[tokio::test]
// Keep the ordered database, authorization and RPC observations in one fixture.
#[allow(clippy::too_many_lines)]
async fn sqlite_schema_auth_preview_apply_and_atomicity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    native
        .execute_batch(
            "CREATE TABLE indexed (id INTEGER PRIMARY KEY, value TEXT);
        INSERT INTO indexed VALUES (1,'same'),(2,'same');",
        )
        .unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let request = p::ReadSnapshotRequest {
        session_id: id(),
        target: Some(target("main", "indexed")),
    };
    let err = SchemaServiceClient::new(client.channel.clone())
        .read_snapshot(request)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::Unauthenticated);
    let mcp = SystemServiceClient::with_interceptor(client.channel.clone(), client.auth.clone())
        .get_mcp_server_status(Empty {})
        .await;
    assert_eq!(mcp.unwrap_err().code(), Code::Unimplemented);
    let profile = client
        .profile(
            "SQLite schema fixture",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    assert_code(
        &client.open(&profile, Some(2)).await.unwrap_err(),
        "schema.stale",
    );
    let mut spoofed = profile.clone();
    spoofed.params.as_mut().unwrap().host = dir.path().join("other.sqlite").display().to_string();
    assert_code(
        &client.open(&spoofed, Some(1)).await.unwrap_err(),
        "schema.stale",
    );

    let ordinary = client.open(&profile, None).await.unwrap().session_id;
    let capabilities = client
        .schema()
        .get_field_capabilities(p::GetFieldCapabilitiesRequest {
            session_id: ordinary.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!capabilities.read_only);
    assert!(
        capabilities
            .editable_properties
            .contains(&"collation".to_owned())
    );
    assert!(
        !capabilities
            .editable_properties
            .contains(&"character_set".to_owned())
    );
    let structure = &capabilities.structure_capabilities;
    assert!(structure.iter().any(|key| key == "index.descending"));
    assert!(structure.iter().any(|key| key == "index.collation"));
    assert!(!structure.iter().any(|key| key == "option.comment"));
    let flags = client.snapshot(&ordinary, "main", "indexed").await;
    assert_eq!(
        flags.actions["add_column"],
        p::SchemaAvailability::PermissionDenied as i32
    );
    let session = client.session(&profile).await;
    let error = QueryServiceClient::with_interceptor(client.channel.clone(), client.auth.clone())
        .execute(p::ExecuteQueryRequest {
            session_id: session.clone(),
            sql: "SELECT 1".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_code(&error, "schema.blocked");

    let original = client.snapshot(&session, "main", "indexed").await;
    assert_eq!(original.primary_key, ["id"]);
    for group in ["primary_key", "indexes", "constraints", "options"] {
        assert_eq!(
            original.coverage[group],
            p::SchemaAvailability::Available as i32
        );
    }
    assert_eq!(original.columns[0].properties["identity_alias"], "true");
    assert_eq!(original.field_capabilities.as_ref(), Some(&capabilities));
    assert!(
        original
            .native_definition
            .as_deref()
            .unwrap()
            .contains("CREATE TABLE")
    );
    let first_draft = id();
    let first = client
        .preview(&session, &first_draft, vec![add(&original, "new field")])
        .await;
    let duplicate = client
        .preview(&session, &first_draft, vec![add(&original, "new field")])
        .await;
    assert_eq!(first.steps, duplicate.steps);
    assert_code(
        &client.apply(&session, &first).await.unwrap_err(),
        "schema.stale",
    );
    let another = client.session(&profile).await;
    assert_code(
        &client.apply(&another, &duplicate).await.unwrap_err(),
        "schema.stale",
    );
    assert_eq!(
        native
            .query_row(
                "SELECT count(*) FROM pragma_table_info('indexed')",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );

    native
        .execute_batch("ALTER TABLE indexed ADD COLUMN competitor INT")
        .unwrap();
    let expired = client.apply(&session, &duplicate).await.unwrap();
    assert_eq!(expired.state, p::SchemaOperationState::Failed as i32);
    assert_eq!(expired.steps[0].error_code.as_deref(), Some("schema.stale"));

    let absent = client.snapshot(&session, "main", "atomic_target").await;
    let changed = client.snapshot(&session, "main", "indexed").await;
    let unique = p::SchemaDraftStep {
        snapshot_id: changed.snapshot_id,
        action: Some(p::schema_draft_step::Action::CreateIndex(
            p::SchemaCreateIndex {
                name: "must_be_unique".to_owned(),
                columns: vec!["value".into()],
                unique: true,
            },
        )),
    };
    let atomic = client
        .preview(&session, &id(), vec![create(&absent), unique])
        .await;
    assert_eq!(atomic.atomicity, p::SchemaAtomicity::Transactional as i32);
    let failed = client.apply(&session, &atomic).await.unwrap();
    assert_eq!(failed.state, p::SchemaOperationState::Failed as i32);
    assert_eq!(failed.steps[0].state, p::SchemaStepState::RolledBack as i32);
    assert_eq!(
        native
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='atomic_target'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );

    let absent = client.snapshot(&session, "main", "committed").await;
    let preview = client.preview(&session, &id(), vec![create(&absent)]).await;
    let (applied, repeated) = tokio::join!(
        client.apply(&session, &preview),
        client.apply(&session, &preview)
    );
    let results = [applied, repeated];
    assert!(results.iter().any(|result| {
        result
            .as_ref()
            .is_ok_and(|op| op.state == p::SchemaOperationState::Succeeded as i32)
    }));
    let confirmed = client.apply(&session, &preview).await.unwrap();
    assert_eq!(confirmed.state, p::SchemaOperationState::Succeeded as i32);
    assert!(confirmed.readback[0].exists);
    assert_eq!(
        native
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='committed'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let mut wrong = preview.clone();
    wrong.revision = 2;
    assert_code(
        &client.apply(&session, &wrong).await.unwrap_err(),
        "schema.stale",
    );
    native
        .execute("INSERT INTO committed VALUES (23)", [])
        .unwrap();
    let original = client.snapshot(&session, "main", "committed").await;
    let rename = client
        .preview(
            &session,
            &id(),
            vec![p::SchemaDraftStep {
                snapshot_id: original.snapshot_id,
                action: Some(p::schema_draft_step::Action::RenameTable("renamed".into())),
            }],
        )
        .await;
    assert!(client.snapshot(&session, "main", "committed").await.exists);
    let renamed = client.apply(&session, &rename).await.unwrap();
    assert_eq!(renamed.state, p::SchemaOperationState::Succeeded as i32);
    assert_eq!(
        renamed.affected_targets,
        [target("main", "committed"), target("main", "renamed")]
    );
    assert!(!renamed.readback[0].exists);
    let proof = &renamed.readback[1];
    assert!(proof.identity_evidence.is_some());
    let actual = client.snapshot(&session, "main", "renamed").await;
    assert_eq!(actual.identity_evidence, proof.identity_evidence);
    assert_eq!(actual.fingerprint, proof.fingerprint);
    let ddl = actual.native_definition.unwrap();
    native.execute_batch("DROP TABLE renamed").unwrap();
    native.execute_batch(&ddl).unwrap();
    let replacement = client.snapshot(&session, "main", "renamed").await;
    assert_eq!(replacement.fingerprint, proof.fingerprint);
    assert_ne!(replacement.identity_evidence, proof.identity_evidence);

    drop(client);
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn sqlite_batch_drop_has_exact_targets_and_rejects_stale_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batch.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    native
        .execute_batch(
            "CREATE TABLE one (id INTEGER);
         CREATE TABLE two (id INTEGER);
         CREATE TABLE omitted (id INTEGER);
         INSERT INTO one VALUES (1);
         INSERT INTO omitted VALUES (9);",
        )
        .unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let profile = client
        .profile(
            "Batch fixture",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let session = client.session(&profile).await;
    let make_preview = || async {
        let mut steps = Vec::new();
        for name in ["one", "two"] {
            let snapshot = client.snapshot(&session, "main", name).await;
            steps.push(p::SchemaDraftStep {
                snapshot_id: snapshot.snapshot_id,
                action: Some(p::schema_draft_step::Action::DropTable(
                    p::SchemaDropTable {},
                )),
            });
        }
        client.preview(&session, &id(), steps).await
    };
    let exists = |name| {
        native
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
                [name],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    };
    let preview = make_preview().await;
    assert_eq!(preview.atomicity, p::SchemaAtomicity::Transactional as i32);
    assert_eq!(
        preview
            .steps
            .iter()
            .map(|step| step.target.as_ref().unwrap().name.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(exists("one") && exists("two") && exists("omitted"));
    native
        .execute_batch("ALTER TABLE two ADD COLUMN external_change TEXT")
        .unwrap();
    let receipt = client.apply(&session, &preview).await.unwrap();
    assert_eq!(receipt.state, p::SchemaOperationState::Failed as i32);
    assert!(exists("one") && exists("two") && exists("omitted"));

    let current = make_preview().await;
    let receipt = client.apply(&session, &current).await.unwrap();
    assert_eq!(receipt.state, p::SchemaOperationState::Succeeded as i32);
    assert_eq!(receipt.readback.len(), 2);
    assert!(receipt.readback.iter().all(|proof| !proof.exists));
    assert!(!exists("one") && !exists("two") && exists("omitted"));
    assert_eq!(
        native
            .query_row("SELECT id FROM omitted", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        9
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

async fn companion(executable: &str, root: &Path) -> (Child, Client) {
    let socket = root.join("schema.sock");
    let endpoint = root.join("schema-endpoint.json");
    for previous in [&socket, &endpoint] {
        if previous.exists() {
            std::fs::remove_file(previous).unwrap();
        }
    }
    let mut command = Command::new(executable);
    command
        .args(["--socket"])
        .arg(&socket)
        .arg("--endpoint-file")
        .arg(&endpoint)
        .arg("--log-filter")
        .arg("warn")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .kill_on_drop(true);
    let child = command.spawn().unwrap();
    let info = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Ok(info) = read_endpoint_file(&endpoint) {
                break info;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let client = Client::connect(socket, &info.token).await;
    (child, client)
}

fn maria_params(port: u32, username: &str) -> p::ConnectionParams {
    p::ConnectionParams {
        driver_id: "mariadb".into(),
        database: "s26_schema_rpc".into(),
        host: "127.0.0.1".into(),
        port,
        username: username.into(),
        tls_mode: p::TlsMode::Disabled as i32,
        ..Default::default()
    }
}

async fn sql(client: &Client, session: &str, query: &str) {
    QueryServiceClient::with_interceptor(client.channel.clone(), client.auth.clone())
        .execute(p::ExecuteQueryRequest {
            session_id: session.to_owned(),
            sql: query.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
}

fn get(session: &str, operation: &str) -> p::GetOperationRequest {
    p::GetOperationRequest {
        session_id: session.to_owned(),
        operation_id: operation.to_owned(),
    }
}

async fn pending(client: &Client, session: &str) -> Vec<p::SchemaOperation> {
    client
        .schema()
        .list_unsettled_operations(p::ListUnsettledOperationsRequest {
            session_id: session.to_owned(),
        })
        .await
        .unwrap()
        .into_inner()
        .operations
}

#[tokio::test]
#[ignore = "requires an isolated MariaDB, reply-loss proxy and companion executable"]
// The same authenticated profile and journal must survive the actual process restart.
#[allow(clippy::too_many_lines)]
async fn mariadb_real_partial_loss_and_process_restart_recovery() {
    let (Ok(binary), Ok(direct), Ok(proxy)) = (
        std::env::var("SQARVO_SCHEMA_TEST_BACKEND"),
        std::env::var("SQARVO_SCHEMA_MARIA_PORT"),
        std::env::var("SQARVO_SCHEMA_PROXY_PORT"),
    ) else {
        panic!("Requires isolated MariaDB, reply-loss proxy and companion executable");
    };
    let direct = direct.parse().unwrap();
    let proxy = proxy.parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (mut child, client) = companion(&binary, dir.path()).await;
    let mcp = SystemServiceClient::with_interceptor(client.channel.clone(), client.auth.clone())
        .get_mcp_server_status(Empty {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(mcp.state, p::mcp_server_status::State::Stopped as i32);
    let profile = client
        .profile(
            "Proxy MariaDB fixture",
            maria_params(proxy, "s26_schema_fixture"),
        )
        .await;
    let alias = client
        .profile(
            "Direct MariaDB fixture",
            maria_params(direct, "s26_schema_fixture"),
        )
        .await;
    let limited = client
        .profile(
            "Read-only MariaDB fixture",
            maria_params(direct, "s26_schema_limited"),
        )
        .await;
    let external = client.open(&alias, None).await.unwrap().session_id;
    sql(
        &client,
        &external,
        "DROP TABLE IF EXISTS ddl_ack_unknown, s26_first, s26_second, s26_after",
    )
    .await;
    let connection = client.session(&profile).await;
    let unprivileged = client.session(&limited).await;
    let denied = client
        .snapshot(&unprivileged, "s26_schema_rpc", "s26_after")
        .await;
    assert_eq!(
        denied.actions["create_table"],
        p::SchemaAvailability::PermissionDenied as i32
    );

    let first = client
        .snapshot(&connection, "s26_schema_rpc", "s26_first")
        .await;
    let second = client
        .snapshot(&connection, "s26_schema_rpc", "s26_second")
        .await;
    let preview = client
        .preview(&connection, &id(), vec![create(&first), create(&second)])
        .await;
    assert_eq!(preview.atomicity, p::SchemaAtomicity::ImplicitCommit as i32);
    sql(
        &client,
        &external,
        "CREATE TABLE s26_second (winner INT) ENGINE=InnoDB",
    )
    .await;
    let partial = client.apply(&connection, &preview).await.unwrap();
    assert_eq!(partial.state, p::SchemaOperationState::Partial as i32);
    assert_eq!(partial.steps[0].state, p::SchemaStepState::Confirmed as i32);
    assert!(
        client
            .snapshot(&external, "s26_schema_rpc", "s26_first")
            .await
            .exists
    );
    assert_eq!(
        client
            .snapshot(&external, "s26_schema_rpc", "s26_second")
            .await
            .columns[0]
            .name,
        "winner"
    );

    let absent = client
        .snapshot(&connection, "s26_schema_rpc", "ddl_ack_unknown")
        .await;
    let lost = client
        .preview(&connection, &id(), vec![create(&absent)])
        .await;
    let unknown = client.apply(&connection, &lost).await.unwrap();
    assert_eq!(unknown.state, p::SchemaOperationState::Unknown as i32);
    assert_eq!(
        unknown.steps[0].state,
        p::SchemaStepState::Unconfirmed as i32
    );
    assert!(
        client
            .snapshot(&external, "s26_schema_rpc", "ddl_ack_unknown")
            .await
            .exists
    );

    child.kill().await.unwrap();
    drop(client);
    let (mut restarted, client) = companion(&binary, dir.path()).await;
    let mut edited = profile.clone();
    edited.name = "Revised synthetic profile".to_owned();
    let updated = ConnectionProfileServiceClient::with_interceptor(
        client.channel.clone(),
        client.auth.clone(),
    )
    .save_profile(p::SaveProfileRequest {
        profile: Some(edited),
        expected_revision: Some(profile.revision),
    })
    .await
    .unwrap()
    .into_inner();
    assert_eq!(updated.revision, profile.revision + 1);
    assert_code(
        &client
            .open(&profile, Some(profile.revision))
            .await
            .unwrap_err(),
        "schema.stale",
    );
    let rebound = client.session(&updated).await;
    let other = client.session(&alias).await;
    let external = client.open(&alias, None).await.unwrap().session_id;
    assert_eq!(
        pending(&client, &other).await,
        Vec::<p::SchemaOperation>::new()
    );
    assert_eq!(
        client
            .schema()
            .get_operation(get(&other, &lost.operation_id))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    let records = pending(&client, &rebound).await;
    assert_eq!(records.len(), 1);
    let recovered_id = records[0].operation_id.clone();
    assert_eq!(recovered_id, lost.operation_id);

    // Saving from an alias or a revised profile cannot implicitly release old work.
    for session in [&other, &rebound] {
        assert_code(
            &client
                .schema()
                .prepare_save(p::PrepareSaveRequest {
                    session_id: session.clone(),
                })
                .await
                .unwrap_err(),
            "schema.unsettled",
        );
    }
    assert_eq!(pending(&client, &rebound).await.len(), 1);

    let absent = client.snapshot(&other, "s26_schema_rpc", "s26_after").await;
    let blocked = client.preview(&other, &id(), vec![create(&absent)]).await;
    assert_code(
        &client.apply(&other, &blocked).await.unwrap_err(),
        "schema.unsettled",
    );

    let reviewed = client
        .schema()
        .inspect_recovery(get(&rebound, &recovered_id))
        .await
        .unwrap()
        .into_inner();
    assert!(reviewed.evidence[0].exists);
    let mut resolve = p::ResolveRecoveryRequest {
        session_id: rebound.clone(),
        operation_id: recovered_id.clone(),
        recovery_token: reviewed.recovery_token,
        confirmed: false,
    };
    assert_code(
        &client
            .schema()
            .resolve_recovery(resolve.clone())
            .await
            .unwrap_err(),
        "schema.blocked",
    );
    resolve.confirmed = true;
    let refreshed = client
        .schema()
        .inspect_recovery(get(&rebound, &recovered_id))
        .await
        .unwrap()
        .into_inner();
    assert_code(
        &client
            .schema()
            .resolve_recovery(resolve.clone())
            .await
            .unwrap_err(),
        "schema.stale",
    );
    resolve.recovery_token = refreshed.recovery_token;
    sql(
        &client,
        &external,
        "ALTER TABLE ddl_ack_unknown ADD COLUMN review_changed INT",
    )
    .await;
    assert_code(
        &client
            .schema()
            .resolve_recovery(resolve.clone())
            .await
            .unwrap_err(),
        "schema.stale",
    );
    let current = client
        .schema()
        .inspect_recovery(get(&rebound, &recovered_id))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(current.evidence, reviewed.evidence);
    resolve.recovery_token = current.recovery_token;
    let resolved = client
        .schema()
        .resolve_recovery(resolve)
        .await
        .unwrap()
        .into_inner();
    assert!(resolved.recovery_confirmed);
    assert_eq!(resolved.state, p::SchemaOperationState::Unknown as i32);
    assert_eq!(
        pending(&client, &rebound).await,
        Vec::<p::SchemaOperation>::new()
    );

    assert_code(
        &client.apply(&rebound, &lost).await.unwrap_err(),
        "schema.stale",
    );
    let after = client.snapshot(&other, "s26_schema_rpc", "s26_after").await;
    let new_plan = client.preview(&other, &id(), vec![create(&after)]).await;
    assert_eq!(
        client.apply(&other, &new_plan).await.unwrap().state,
        p::SchemaOperationState::Succeeded as i32
    );
    sql(
        &client,
        &external,
        "DROP TABLE ddl_ack_unknown, s26_first, s26_second, s26_after",
    )
    .await;
    restarted.kill().await.unwrap();
}
