//! Authenticated `SchemaService` against real SQLite and optional isolated MariaDB.

#![cfg(unix)]

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use http::Uri;
use hyper_util::rt::TokioIo;
use rusqlite::OptionalExtension;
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

#[derive(Clone)]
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
                allow_duplicate_target: false,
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
        self.snapshot_target(session, target(namespace, name)).await
    }

    async fn snapshot_target(
        &self,
        session: &str,
        target: p::SchemaTarget,
    ) -> p::ReadSnapshotResponse {
        self.schema()
            .read_snapshot(p::ReadSnapshotRequest {
                session_id: session.to_owned(),
                target: Some(target),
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
        self.try_preview(session, draft, steps).await.unwrap()
    }

    async fn try_preview(
        &self,
        session: &str,
        draft: &str,
        steps: Vec<p::SchemaDraftStep>,
    ) -> Result<p::PreviewPlanResponse, Status> {
        self.schema()
            .preview_plan(p::PreviewPlanRequest {
                session_id: session.to_owned(),
                draft_id: draft.to_owned(),
                revision: 1,
                steps,
            })
            .await
            .map(tonic::Response::into_inner)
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

    async fn preview_data(
        &self,
        session: &str,
        request_id: &str,
        catalog: &str,
        sql: &str,
    ) -> Result<p::PreviewViewDataResponse, Status> {
        self.schema()
            .preview_view_data(p::PreviewViewDataRequest {
                session_id: session.to_owned(),
                request_id: request_id.to_owned(),
                catalog: catalog.to_owned(),
                sql: sql.to_owned(),
            })
            .await
            .map(tonic::Response::into_inner)
    }

    async fn cancel_preview(&self, session: &str, request_id: &str) {
        self.schema()
            .cancel_view_preview(p::CancelViewPreviewRequest {
                session_id: session.to_owned(),
                request_id: request_id.to_owned(),
            })
            .await
            .unwrap();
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

fn view_target(namespace: &str, name: &str) -> p::SchemaTarget {
    p::SchemaTarget {
        kind: p::SchemaObjectKind::View as i32,
        ..target(namespace, name)
    }
}

fn view_step(
    snapshot: &p::ReadSnapshotResponse,
    action: p::schema_draft_step::Action,
) -> p::SchemaDraftStep {
    p::SchemaDraftStep {
        snapshot_id: snapshot.snapshot_id.clone(),
        action: Some(action),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
// One real physical session is reused after denial, cancellation and budget exhaustion.
async fn sqlite_view_data_preview_is_bounded_and_cannot_write() {
    use p::ViewPreviewState;

    let dir = private_fixture();
    let path = dir.path().join("preview.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    native
        .execute_batch(
            "CREATE TABLE source (id INTEGER PRIMARY KEY, payload BLOB);
         WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<130)
         INSERT INTO source (id) SELECT n FROM ids;
         UPDATE source SET payload=zeroblob(1100000) WHERE id=3;
         CREATE VIEW alias_view AS SELECT id FROM source;",
        )
        .unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let profile = client
        .profile(
            "SQLite R1 preview fixture",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let session = client.session(&profile).await;
    let ordinary = client.open(&profile, None).await.unwrap().session_id;
    assert_code(
        &client
            .preview_data(&ordinary, &id(), "main", "SELECT 1")
            .await
            .unwrap_err(),
        "schema.blocked",
    );
    let bounded = client
        .preview_data(&session, &id(), "main", "SELECT id FROM SOURCE ORDER BY id")
        .await
        .unwrap();
    assert_eq!(bounded.state, ViewPreviewState::RowLimit as i32);
    assert_eq!(bounded.rows.len(), 100);
    assert_eq!(bounded.source_tables, ["source"]);
    let meta = bounded.result_meta.unwrap();
    assert!(meta.read_only);
    assert_eq!(meta.columns[0].name, "id");
    let empty = client
        .preview_data(
            &session,
            &id(),
            "main",
            "SELECT id AS empty_id FROM source WHERE 0",
        )
        .await
        .unwrap();
    assert_eq!(empty.state, ViewPreviewState::Complete as i32);
    assert_eq!(
        empty.rows,
        [] as [sqarvo_rpc_server::proto::common::v1::Row; 0]
    );
    assert_eq!(empty.result_meta.unwrap().columns[0].name, "empty_id");
    assert_eq!(empty.source_tables, ["source"]);
    let wide = client
        .preview_data(
            &session,
            &id(),
            "main",
            "SELECT payload FROM source ORDER BY id",
        )
        .await
        .unwrap();
    assert_eq!(wide.state, ViewPreviewState::ByteLimit as i32);
    assert_eq!(wide.rows.len(), 2);

    for sql in [
        "SELECT 1; DELETE FROM source",
        "CREATE VIEW pending AS SELECT id FROM source",
        "UPDATE source SET id=1",
        "WITH changed AS (DELETE FROM source RETURNING id) SELECT * FROM changed",
        "SELECT id FROM source FOR UPDATE",
        "SELECT * FROM pragma_table_info('source')",
        "SELECT load_extension('not_a_fixture')",
        "SELECT readfile('not_a_fixture')",
        "SELECT nonexistent_user_function(id) FROM source",
        "SELECT id FROM alias_view",
        "SELECT ?",
    ] {
        assert_code(
            &client
                .preview_data(&session, &id(), "main", sql)
                .await
                .unwrap_err(),
            "view_preview.unsupported",
        );
    }
    assert!(
        client
            .preview_data(&session, &id(), "temp", "SELECT 1")
            .await
            .is_err()
    );
    let uuid = id();
    client.cancel_preview(&session, &uuid).await;
    let stopped = client
        .preview_data(&session, &uuid, "main", "SELECT 1")
        .await
        .unwrap();
    assert_eq!(stopped.state, ViewPreviewState::Cancelled as i32);
    assert!(stopped.result_meta.is_none());

    let uuid = id();
    let query = "WITH RECURSIVE ticks(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM ticks WHERE n < 1000000000) SELECT SUM(n) FROM ticks";
    let (result, ()) = tokio::join!(client.preview_data(&session, &uuid, "main", query), async {
        tokio::time::sleep(Duration::from_millis(75)).await;
        assert!(
            client
                .preview_data(&session, &id(), "main", "SELECT 1")
                .await
                .is_err()
        );
        client.cancel_preview(&session, &uuid).await;
    });
    assert_eq!(result.unwrap().state, ViewPreviewState::Cancelled as i32);
    let timed_out = tokio::time::timeout(
        Duration::from_secs(7),
        client.preview_data(&session, &id(), "main", query),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(timed_out.state, ViewPreviewState::TimedOut as i32);

    let retry = client
        .preview_data(
            &session,
            &id(),
            "main",
            "SELECT id FROM source WHERE id = 17",
        )
        .await
        .unwrap();
    assert_eq!(retry.rows.len(), 1);
    assert_eq!(retry.state, ViewPreviewState::Complete as i32);
    assert_eq!(
        native
            .query_row("SELECT count(*) FROM source", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        130
    );
    assert!(
        !native
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='pending')",
                [],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires the isolated S30-R1 MariaDB preview fixture"]
// Compare invoker and limited profiles on one fixture with no session replacement.
#[allow(clippy::too_many_lines)]
async fn mariadb_view_data_preview_keeps_invoker_rights_and_rejects_functions() {
    use p::ViewPreviewState;
    use sqarvo_rpc_server::proto::common::v1::column_value::Value::Int64Value;

    let port = std::env::var("SQARVO_S30R1_MARIADB_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let dir = private_fixture();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let database = "s30r1_view_ui";
    let mut credentials = p::credential_service_client::CredentialServiceClient::with_interceptor(
        client.channel.clone(),
        client.auth.clone(),
    );
    let mut sessions = Vec::new();
    for user in ["s30r1_view_ui", "s30r1_limited"] {
        let credential = credentials
            .store_credential(p::StoreCredentialRequest {
                credential_ref: format!("sqarvo:conn/{}", id()),
                secret: "s30r1_fixture_only".into(),
            })
            .await
            .unwrap()
            .into_inner()
            .credential_ref;
        let profile = client
            .profile(
                user,
                p::ConnectionParams {
                    database: database.into(),
                    credential_ref: credential,
                    ..maria_params(port, user)
                },
            )
            .await;
        sessions.push(client.session(&profile).await);
    }
    let writer = &sessions[0];
    let read = |session, query| {
        client.preview_data(
            session,
            "a2fcf6a9-734c-4347-90bd-d79598b483e5",
            database,
            query,
        )
    };
    let bounded = read(
        writer,
        "SELECT s.id, s.label FROM sample AS s ORDER BY s.id",
    )
    .await
    .unwrap();
    assert_eq!(bounded.state, ViewPreviewState::RowLimit as i32);
    assert_eq!(bounded.rows.len(), 100);
    assert_eq!(bounded.source_tables, ["sample"]);
    assert!(bounded.result_meta.unwrap().read_only);
    let offset = read(
        writer,
        "SELECT id FROM sample ORDER BY id LIMIT 1000 OFFSET 9",
    )
    .await
    .unwrap();
    assert_eq!(offset.state, ViewPreviewState::RowLimit as i32);
    assert_eq!(offset.rows.len(), 100);
    assert_eq!(offset.rows[0].values[0].value, Some(Int64Value(10)));
    let empty = read(writer, "SELECT id AS selected_id FROM sample WHERE 0")
        .await
        .unwrap();
    assert_eq!(empty.state, ViewPreviewState::Complete as i32);
    assert_eq!(empty.result_meta.unwrap().columns[0].name, "selected_id");
    let exact = read(writer, "SELECT id FROM sample WHERE id <= 100")
        .await
        .unwrap();
    assert_eq!(exact.state, ViewPreviewState::Complete as i32);
    assert_eq!(exact.rows.len(), 100);
    let wide = read(
        writer,
        "SELECT CAST(label AS CHAR(4000)) AS item FROM sample",
    )
    .await
    .unwrap();
    assert_eq!(wide.state, ViewPreviewState::ByteLimit as i32);
    assert_eq!(
        wide.rows,
        [] as [sqarvo_rpc_server::proto::common::v1::Row; 0]
    );
    assert_eq!(wide.result_meta.unwrap().columns[0].name, "item");
    let timed_out = read(
        writer,
        "SELECT a.id + b.id + c.id + d.id + e.id AS total
         FROM sample a CROSS JOIN sample b CROSS JOIN sample c
         CROSS JOIN sample d CROSS JOIN sample e ORDER BY total LIMIT 1",
    )
    .await
    .unwrap();
    assert_eq!(timed_out.state, ViewPreviewState::TimedOut as i32);
    let after_timeout = read(writer, "SELECT id FROM sample WHERE id=7")
        .await
        .unwrap();
    assert_eq!(after_timeout.rows[0].values[0].value, Some(Int64Value(7)));
    let observed = client
        .snapshot_target(writer, view_target(database, "observed"))
        .await;
    let native = observed.native_definition.as_deref().unwrap();
    assert!(native.contains("ALGORITHM=MERGE"));
    assert!(native.contains("DEFINER="));
    assert!(native.contains("SQL SECURITY INVOKER"));
    assert!(native.ends_with("WITH LOCAL CHECK OPTION"));
    assert_eq!(observed.options["check_option"], "LOCAL");
    assert_eq!(
        observed.actions["alter_view"],
        p::SchemaAvailability::PermissionDenied as i32
    );
    let draft = observed.view_query.as_deref().unwrap();
    assert!(!draft.contains("CHECK OPTION"));
    let result = read(writer, draft).await.unwrap();
    assert_eq!(result.rows[0].values[0].value, Some(Int64Value(7)));
    for sql in [
        "SELECT COUNT (1)",
        "SELECT id FROM sample FOR UPDATE",
        "SELECT id FROM sample INTO @s30var",
        "SELECT id FROM sample; DELETE FROM sample",
        "SELECT 1 /*! INTO OUTFILE 'unused-fixture-name' */",
        "SELECT GET_LOCK('not-a-product-lock', 1)",
        "SELECT id FROM observed_definer",
    ] {
        assert!(
            read(writer, sql).await.is_err(),
            "unsafe sample was admitted"
        );
    }
    let limited = &sessions[1];
    assert!(
        client
            .snapshot_target(limited, view_target(database, "observed_definer"))
            .await
            .exists
    );
    assert!(
        read(limited, "SELECT id FROM private_sample")
            .await
            .is_err()
    );
    let still_readable = read(limited, "SELECT id FROM sample WHERE id=7")
        .await
        .unwrap();
    assert_eq!(still_readable.rows.len(), 1);
    assert!(
        !client
            .snapshot_target(writer, view_target(database, "s30r1_pending"))
            .await
            .exists
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
// Keep the original session and observer through preview, rollback and confirmed drop.
#[allow(clippy::too_many_lines)]
async fn sqlite_views_create_alter_read_drop_and_rollback() {
    use p::schema_draft_step::Action::{AlterView, CreateView, DropView};

    let dir = private_fixture();
    let path = dir.path().join("views.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    native
        .execute_batch(
            "CREATE TABLE source (id INTEGER PRIMARY KEY);
         INSERT INTO source VALUES (17);
         CREATE VIEW other_view AS SELECT id FROM source;",
        )
        .unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let profile = client
        .profile(
            "SQLite views",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let session = client.session(&profile).await;
    let target = view_target("main", "v");
    let read = || client.snapshot_target(&session, target.clone());
    let absent = read().await;
    assert_eq!(
        absent.coverage["existence"],
        p::SchemaAvailability::Available as i32
    );
    let source = "SELECT id FROM source";
    assert_eq!(
        absent.actions["create_view"],
        p::SchemaAvailability::Available as i32
    );
    for unsafe_sql in [
        "SELECT 1; DROP TABLE source",
        "SELECT ? FROM source",
        "DELETE FROM source RETURNING id",
    ] {
        let request = view_step(&absent, CreateView(unsafe_sql.into()));
        assert!(
            client
                .try_preview(&session, &id(), vec![request])
                .await
                .is_err()
        );
    }
    let invalid = client
        .preview(
            &session,
            &id(),
            vec![view_step(
                &absent,
                CreateView("SELECT missing FROM source".into()),
            )],
        )
        .await;
    let failure = client.apply(&session, &invalid).await.unwrap();
    assert_eq!(failure.state, p::SchemaOperationState::Failed as i32);
    assert_eq!(
        failure.steps[0].state,
        p::SchemaStepState::RolledBack as i32
    );
    assert!(!read().await.exists);

    let plan = client
        .preview(
            &session,
            &id(),
            vec![view_step(&absent, CreateView(source.into()))],
        )
        .await;
    assert_eq!(
        plan.steps[0].sql,
        format!("CREATE VIEW \"main\".\"v\" AS\n{source}")
    );
    assert!(!read().await.exists);
    let created = client.apply(&session, &plan).await.unwrap();
    assert_eq!(created.state, p::SchemaOperationState::Succeeded as i32);
    let existing = read().await;
    assert_eq!(existing.view_query.as_deref(), Some(source));
    assert_eq!(existing.fingerprint, created.readback[0].fingerprint);
    assert_eq!(existing.columns[0].name, "id");
    assert_eq!(
        native
            .query_row("SELECT id FROM v", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        17,
    );

    assert_eq!(
        existing.actions["alter_view"],
        p::SchemaAvailability::Available as i32
    );
    let failed_alter = client
        .preview(
            &session,
            &id(),
            vec![view_step(
                &existing,
                AlterView("SELECT missing FROM source".into()),
            )],
        )
        .await;
    let failure = client.apply(&session, &failed_alter).await.unwrap();
    assert_eq!(failure.state, p::SchemaOperationState::Failed as i32);
    assert_eq!(
        failure.steps[0].state,
        p::SchemaStepState::RolledBack as i32
    );
    assert_eq!(read().await.native_definition, existing.native_definition);

    let changed_query = "SELECT id + 2 AS id FROM source";
    let alter = client
        .preview(
            &session,
            &id(),
            vec![view_step(&existing, AlterView(changed_query.into()))],
        )
        .await;
    assert_eq!(
        alter.steps[0].sql,
        format!("DROP VIEW \"main\".\"v\";\nCREATE VIEW \"main\".\"v\" AS\n{changed_query}")
    );
    assert_eq!(alter.atomicity, p::SchemaAtomicity::Transactional as i32);
    assert_eq!(
        alter.steps[0].concurrency_protection,
        p::SchemaConcurrencyProtection::Transaction as i32,
    );
    assert_eq!(read().await.view_query.as_deref(), Some(source));
    let saved = client.apply(&session, &alter).await.unwrap();
    assert_eq!(saved.state, p::SchemaOperationState::Succeeded as i32);
    assert_eq!(client.apply(&session, &alter).await.unwrap(), saved);
    let existing = read().await;
    assert_eq!(existing.view_query.as_deref(), Some(changed_query));
    assert_eq!(saved.readback[0].fingerprint, existing.fingerprint);
    assert_eq!(
        native
            .query_row("SELECT id FROM v", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        19
    );

    let confirmed = client.apply(&session, &plan).await.unwrap();
    assert_eq!(confirmed, created);
    let drop_plan = client
        .preview(
            &session,
            &id(),
            vec![view_step(&existing, DropView(p::SchemaDropView {}))],
        )
        .await;
    native
        .execute_batch("CREATE VIEW dependent AS SELECT * FROM [v]")
        .unwrap();
    let rejected = client.apply(&session, &drop_plan).await.unwrap();
    assert_eq!(rejected.state, p::SchemaOperationState::Failed as i32);
    let dependent = read().await;
    assert_eq!(
        dependent.actions["drop_view"],
        p::SchemaAvailability::Unknown as i32
    );
    assert!(
        client
            .try_preview(
                &session,
                &id(),
                vec![view_step(&dependent, DropView(p::SchemaDropView {}))]
            )
            .await
            .is_err()
    );
    native.execute_batch("DROP VIEW dependent").unwrap();
    let plan = client
        .preview(
            &session,
            &id(),
            vec![view_step(&read().await, DropView(p::SchemaDropView {}))],
        )
        .await;
    let dropped = client.apply(&session, &plan).await.unwrap();
    assert_eq!(dropped.state, p::SchemaOperationState::Succeeded as i32);
    assert_eq!(dropped.affected_targets, [target]);
    assert!(!dropped.readback[0].exists);
    assert!(
        native
            .query_row("SELECT id FROM v", [], |row| row.get::<_, i64>(0))
            .is_err()
    );
    assert_eq!(
        native
            .query_row("SELECT id FROM other_view", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        17
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn sqlite_strict_create_keeps_competing_native_objects() {
    use p::schema_draft_step::Action::CreateView;

    let directory = private_fixture();
    let path = directory.path().join("names.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    let (client, stop, worker) = sqlite_service(directory.path()).await;
    let profile = client
        .profile(
            "SQLite object name competition",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let session = client.session(&profile).await;
    let name = "r2_table_winner";
    let table = client.snapshot(&session, "main", name).await;
    let plan = client.preview(&session, &id(), vec![create(&table)]).await;
    assert!(plan.steps[0].sql.starts_with("CREATE TABLE "));
    native
        .execute_batch(
            "CREATE TABLE r2_table_winner(value INTEGER); INSERT INTO r2_table_winner VALUES (17)",
        )
        .unwrap();
    let failed = client.apply(&session, &plan).await.unwrap();
    assert_name_conflict(&failed);
    assert_eq!(
        native
            .query_row("SELECT value FROM r2_table_winner", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        17
    );

    let view = client
        .snapshot_target(&session, view_target("main", "r2_view_winner"))
        .await;
    let plan = client
        .preview(
            &session,
            &id(),
            vec![view_step(&view, CreateView("SELECT 19 AS value".into()))],
        )
        .await;
    assert!(plan.steps[0].sql.starts_with("CREATE VIEW "));
    native
        .execute_batch("CREATE VIEW r2_view_winner AS SELECT 23 AS value")
        .unwrap();
    let failed = client.apply(&session, &plan).await.unwrap();
    assert_name_conflict(&failed);
    assert_eq!(
        native
            .query_row("SELECT value FROM r2_view_winner", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        23
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn sqlite_competing_confirmed_creates_observe_the_engine_name_conflict() {
    use p::schema_draft_step::Action::CreateView;

    let directory = private_fixture();
    let path = directory.path().join("parallel.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    let (client, stop, worker) = sqlite_service(directory.path()).await;
    let profile = client
        .profile(
            "SQLite parallel strict creations",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let winner = client.session(&profile).await;
    let loser = client.session(&profile).await;
    for object in [
        target("main", "r2_table_race"),
        view_target("main", "r2_view_race"),
    ] {
        let is_view = object.kind == p::SchemaObjectKind::View as i32;
        let create_draft = |snapshot: &p::ReadSnapshotResponse, value| {
            if is_view {
                view_step(snapshot, CreateView(format!("SELECT {value} AS value")))
            } else {
                create(snapshot)
            }
        };
        let absent = client.snapshot_target(&winner, object.clone()).await;
        let first = client
            .preview(&winner, &id(), vec![create_draft(&absent, 37)])
            .await;
        let absent = client.snapshot_target(&loser, object.clone()).await;
        let second = client
            .preview(&loser, &id(), vec![create_draft(&absent, 79)])
            .await;
        let created = client.apply(&winner, &first).await.unwrap();
        assert_eq!(created.state, p::SchemaOperationState::Succeeded as i32);
        if !is_view {
            native
                .execute("INSERT INTO r2_table_race VALUES (37)", [])
                .unwrap();
        }
        assert_name_conflict(&client.apply(&loser, &second).await.unwrap());
        let query = if is_view {
            "SELECT value FROM r2_view_race"
        } else {
            "SELECT id FROM r2_table_race"
        };
        assert_eq!(
            native
                .query_row(query, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            37
        );
        assert_eq!(client.apply(&winner, &first).await.unwrap(), created);
    }
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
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

fn assert_name_conflict(operation: &p::SchemaOperation) {
    assert_eq!(operation.state, p::SchemaOperationState::Failed as i32);
    assert_eq!(
        operation.steps[0].error_code.as_deref(),
        Some("schema.name_conflict")
    );
}

fn private_fixture() -> tempfile::TempDir {
    // AppPaths creates the nested runtime directory inside this fixture.
    // Its ancestor must be private even with a group-writable shell umask.
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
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
    let credentials = Arc::new(MemoryCredentialStore::new());
    let services = Services::new(
        Arc::new(SessionManager::with_credential_store(
            registry.clone(),
            credentials.clone(),
        )),
        registry,
        Arc::new(QueryRegistry::new(QueryLimits::default())),
        credentials,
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
    let dir = private_fixture();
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
async fn sqlite_create_batch_readback_rejects_replacement_with_restored_cookie() {
    let dir = private_fixture();
    let path = dir.path().join("lifetime.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let params = p::ConnectionParams {
        driver_id: "sqlite".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let profile = client.profile("Create lifetime", params).await;
    let session = client.session(&profile).await;

    let first = client.snapshot(&session, "main", "first").await;
    let second = client.snapshot(&session, "main", "second").await;
    let plan = client
        .preview(&session, &id(), vec![create(&first), create(&second)])
        .await;
    let created = client.apply(&session, &plan).await.unwrap();
    assert_eq!(created.state, p::SchemaOperationState::Succeeded as i32);
    assert_eq!(created.readback.len(), 2);
    for (proof, name) in created.readback.iter().zip(["first", "second"]) {
        let live = client.snapshot(&session, "main", name).await;
        assert_eq!(proof.target.as_ref(), Some(&target("main", name)));
        assert!(proof.exists && proof.identity_evidence.is_some());
        assert_eq!(proof.identity_evidence, live.identity_evidence);
        assert!(proof.creation_evidence.is_some());
        assert_eq!(proof.creation_evidence, live.creation_evidence);
        assert_eq!(proof.fingerprint, live.fingerprint);
    }

    let first = client.snapshot(&session, "main", "replaced").await;
    let second = client.snapshot(&session, "main", "other").await;
    let plan = client
        .preview(&session, &id(), vec![create(&first), create(&second)])
        .await;
    let journal =
        rusqlite::Connection::open(dir.path().join("data/schema/operations.sqlite")).unwrap();
    native.execute_batch("BEGIN IMMEDIATE").unwrap();
    let apply = {
        let (client, session, plan) = (client.clone(), session.clone(), plan.clone());
        tokio::spawn(async move { client.apply(&session, &plan).await.unwrap() })
    };
    // The business lock holds dispatch; the journal lock then holds settlement
    // after native COMMIT, before the engine can read back either definition.
    wait_for_submitted_schema_step(&journal, &plan.operation_id).await;
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    native.execute_batch("ROLLBACK").unwrap();
    let ddl = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ddl = native
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE name = 'replaced' AND type = 'table'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .unwrap();
            if let Some(ddl) = ddl {
                break ddl;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("native CREATE committed before engine readback");
    let cookie: i32 = native
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    native
        .execute_batch("BEGIN IMMEDIATE; DROP TABLE replaced")
        .unwrap();
    native.execute_batch(&ddl).unwrap();
    native
        .execute_batch("INSERT INTO replaced VALUES (47); COMMIT")
        .unwrap();
    native
        .pragma_update(None, "schema_version", cookie)
        .unwrap();
    journal.execute_batch("ROLLBACK").unwrap();

    let operation = apply.await.unwrap();
    assert_eq!(operation.state, p::SchemaOperationState::Succeeded as i32);
    let confirmed = p::SchemaStepState::Confirmed as i32;
    assert_eq!(operation.steps.len(), 2);
    assert!(operation.steps.iter().all(|step| step.state == confirmed));
    assert_eq!(operation.readback, Vec::new());
    let persisted = receipt(&client, &session, &plan.operation_id).await;
    assert_eq!(persisted.readback, operation.readback);
    let live = client.snapshot(&session, "main", "replaced").await;
    assert_eq!(live.native_definition.as_deref(), Some(ddl.as_str()));
    assert!(live.identity_evidence.is_some());
    assert_eq!(live.creation_evidence, None);
    assert_eq!(
        native
            .query_row("SELECT id FROM replaced", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        47
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

async fn wait_for_submitted_schema_step(journal: &rusqlite::Connection, operation_id: &str) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if journal_body(journal, operation_id)
                .is_some_and(|body| body.contains("\"state\":\"Unconfirmed\""))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dispatch intent persisted while SQLite is locked");
}

#[tokio::test]
async fn sqlite_late_creation_proof_is_scoped_to_its_operation_and_native_session() {
    let dir = private_fixture();
    let path = dir.path().join("late-creation.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let params = p::ConnectionParams {
        driver_id: "sqlite".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let profile = client.profile("Late creation proof", params).await;
    let session = client.session(&profile).await;
    let target = view_target("main", "late_view");
    let snapshot = client.snapshot_target(&session, target.clone()).await;
    let create_view = view_step(
        &snapshot,
        p::schema_draft_step::Action::CreateView("SELECT 7 AS value".into()),
    );
    let plan = client.preview(&session, &id(), vec![create_view]).await;
    let journal_path = dir.path().join("data/schema/operations.sqlite");
    native.execute_batch("BEGIN IMMEDIATE").unwrap();
    let apply = {
        let (client, session, plan) = (client.clone(), session.clone(), plan.clone());
        tokio::spawn(async move { client.apply(&session, &plan).await.unwrap() })
    };
    let journal = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(journal) = rusqlite::Connection::open_with_flags(
                &journal_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            ) {
                // The file can be created before the journal's table exists.
                if journal.prepare("SELECT id FROM operation").is_ok() {
                    break journal;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    wait_for_submitted_schema_step(&journal, &plan.operation_id).await;
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    native.execute_batch("ROLLBACK").unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            native.query_row("SELECT value FROM late_view", [], |row| row
                .get::<_, i64>(0)),
            Ok(7)
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Block observation without changing the committed database.
    native.execute_batch("BEGIN EXCLUSIVE").unwrap();
    journal.execute_batch("ROLLBACK").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let state = receipt(&client, &session, &plan.operation_id).await;
            if state.state == p::SchemaOperationState::Succeeded as i32 {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(early.readback, Vec::new());
    native.execute_batch("ROLLBACK").unwrap();
    let applied = apply.await.unwrap();
    let late = receipt(&client, &session, &early.operation_id).await;
    assert_eq!(late, applied);
    let proof = &late.readback[0];
    assert!(proof.creation_evidence.is_some());
    let original = client.snapshot_target(&session, target.clone()).await;
    assert_eq!(original.creation_evidence, proof.creation_evidence);
    let independent = client.session(&profile).await;
    let same_view = client.snapshot_target(&independent, target).await;
    assert_eq!(same_view.identity_evidence, original.identity_evidence);
    assert_eq!(same_view.fingerprint, original.fingerprint);
    assert_eq!(same_view.creation_evidence, None);
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn sqlite_batch_drop_has_exact_targets_and_rejects_stale_members() {
    let dir = private_fixture();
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

fn journal_body(journal: &rusqlite::Connection, operation: &str) -> Option<String> {
    journal
        .query_row(
            "SELECT body FROM operation WHERE id = ?1",
            [operation],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

async fn receipt(client: &Client, session: &str, operation: &str) -> p::SchemaOperation {
    client
        .schema()
        .get_operation(get(session, operation))
        .await
        .unwrap()
        .into_inner()
}

async fn wait_for_running(client: &Client, session: &str, operation: &str) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(response) = client.schema().get_operation(get(session, operation)).await
                && response.into_inner().state == p::SchemaOperationState::Running as i32
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("current structure operation recorded in progress");
}

// Exercise the old generated client path to verify v1 compatibility.
#[allow(deprecated)]
async fn legacy_prepare(client: &Client, session: &str) {
    let response = client
        .schema()
        .prepare_save(p::PrepareSaveRequest {
            session_id: session.to_owned(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.reconciled, None);
}

// Exercise the retired endpoints through the same paths old clients still call.
#[allow(deprecated)]
async fn assert_recovery_retired(client: &Client, session: &str, operation: &str) {
    assert_eq!(
        client
            .schema()
            .inspect_recovery(get(session, operation))
            .await
            .unwrap_err()
            .code(),
        Code::Unimplemented
    );
    assert_eq!(
        client
            .schema()
            .resolve_recovery(p::ResolveRecoveryRequest {
                session_id: session.to_owned(),
                operation_id: operation.to_owned(),
                recovery_token: id(),
                confirmed: true,
            })
            .await
            .unwrap_err()
            .code(),
        Code::Unimplemented
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires the actual isolated companion release executable"]
#[allow(clippy::too_many_lines)]
async fn sqlite_live_owner_and_crash_receipt_do_not_gate_new_work() {
    use p::schema_draft_step::Action::CreateView;

    let binary = std::env::var("SQARVO_SCHEMA_TEST_BACKEND").unwrap();
    let directory = private_fixture();
    let root = directory.path();
    let path = root.join("schema.sqlite");
    let native = rusqlite::Connection::open(&path).unwrap();
    native.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    let (mut child, client) = companion(&binary, root).await;
    let profile = client
        .profile(
            "Independent SQLite execution",
            p::ConnectionParams {
                driver_id: "sqlite".into(),
                host: path.display().to_string(),
                ..Default::default()
            },
        )
        .await;
    let session = client.session(&profile).await;
    let other = client.session(&profile).await;
    let subject = "r2_lost_receipt";
    let first = client.snapshot(&session, "main", subject).await;
    let lost = client.preview(&session, &id(), vec![create(&first)]).await;
    let competitor = client.snapshot(&other, "main", subject).await;
    let competing = client
        .preview(&other, &id(), vec![create(&competitor)])
        .await;
    let journal_file = root.join("data/sqarvo/schema/operations.sqlite");
    assert_eq!(
        client
            .schema()
            .get_operation(get(&session, &lost.operation_id))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );

    native.execute_batch("BEGIN IMMEDIATE").unwrap();
    let apply = {
        let client = client.clone();
        let session = session.clone();
        let lost = lost.clone();
        tokio::spawn(async move { client.apply(&session, &lost).await })
    };
    // The business file lock keeps native dispatch waiting after the durable
    // journal records the submitted step. Take the private journal's write lock
    // only after that write, so we can lose the receipt after a real native commit.
    let journal = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Ok(connection) = rusqlite::Connection::open_with_flags(
                &journal_file,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            ) && let Some(before) = journal_body(&connection, &lost.operation_id)
                && before.contains("\"state\":\"Unconfirmed\"")
            {
                break connection;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("durable intent exists before the business write lock is released");
    assert_eq!(
        receipt(&client, &session, &lost.operation_id).await.state,
        p::SchemaOperationState::Running as i32
    );
    assert_code(
        &client.apply(&other, &competing).await.unwrap_err(),
        "schema.conflict_busy",
    );
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    let original = journal_body(&journal, &lost.operation_id).unwrap();
    native.execute_batch("ROLLBACK").unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while native
            .prepare("SELECT id FROM r2_lost_receipt")
            .and_then(|mut statement| statement.exists([]))
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a separate connection observed the committed CREATE");
    child.kill().await.unwrap();
    assert!(apply.await.unwrap().is_err());
    journal.execute_batch("ROLLBACK").unwrap();
    drop(client);

    // Legacy diagnostics above the old admission ceiling must not reject a
    // current operation. Keep the actual crash record newer than these rows.
    for serial in -70..0 {
        let operation = id();
        journal
            .execute(
                "INSERT INTO operation(serial, id, driver, unsettled, body)
                 SELECT ?1, ?2, driver, 1, json_set(body, '$.id', ?2, '$.state', 'Unknown')
                 FROM operation WHERE id = ?3",
                rusqlite::params![serial, operation, lost.operation_id],
            )
            .unwrap();
    }

    let (mut restarted, client) = companion(&binary, root).await;
    let current = client.session(&profile).await;
    let diagnostics = client.session(&profile).await;
    let unknown = receipt(&client, &current, &lost.operation_id).await;
    assert_eq!(unknown.state, p::SchemaOperationState::Unknown as i32);
    assert_eq!(
        unknown.steps[0].state,
        p::SchemaStepState::Unconfirmed as i32
    );
    assert!(!unknown.recovery_confirmed);
    assert_code(
        &client.apply(&current, &lost).await.unwrap_err(),
        "schema.stale",
    );

    let independent = client.snapshot(&current, "main", "r2_independent").await;
    let saved = client
        .preview(&current, &id(), vec![create(&independent)])
        .await;
    native.execute_batch("BEGIN IMMEDIATE").unwrap();
    let apply = {
        let client = client.clone();
        let current = current.clone();
        let saved = saved.clone();
        tokio::spawn(async move { client.apply(&current, &saved).await })
    };
    wait_for_running(&client, &current, &saved.operation_id).await;
    assert_eq!(
        receipt(&client, &diagnostics, &lost.operation_id).await,
        unknown
    );
    native.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        apply.await.unwrap().unwrap().state,
        p::SchemaOperationState::Succeeded as i32
    );
    let related = client.snapshot(&current, "main", subject).await;
    let plan = client
        .preview(&current, &id(), vec![add(&related, "fresh")])
        .await;
    assert_eq!(
        client.apply(&current, &plan).await.unwrap().state,
        p::SchemaOperationState::Succeeded as i32
    );
    let absent = client
        .snapshot_target(&current, view_target("main", "r2_new_view"))
        .await;
    let view = view_step(
        &absent,
        CreateView("SELECT fresh FROM r2_lost_receipt".into()),
    );
    let saved = client.preview(&current, &id(), vec![view]).await;
    assert_eq!(
        client.apply(&current, &saved).await.unwrap().state,
        p::SchemaOperationState::Succeeded as i32
    );
    assert!(
        native
            .prepare("SELECT fresh FROM r2_new_view")
            .unwrap()
            .exists([])
            .is_ok()
    );
    assert_eq!(
        receipt(&client, &current, &lost.operation_id).await,
        unknown
    );
    assert_eq!(
        journal_body(&journal, &lost.operation_id).as_deref(),
        Some(original.as_str())
    );
    assert!(
        journal
            .query_row(
                "SELECT COUNT(*) FROM operation WHERE driver = 'sqlite' AND unsettled = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            <= 64
    );
    restarted.kill().await.unwrap();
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
#[ignore = "requires the isolated S30 MariaDB view fixture and reply-loss proxy"]
#[allow(clippy::too_many_lines)]
async fn mariadb_views_continue_after_a_lost_native_receipt() {
    use p::schema_draft_step::Action::{AlterView, CreateView, DropView};

    let direct = std::env::var("SQARVO_SCHEMA_MARIA_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let proxy = std::env::var("SQARVO_SCHEMA_PROXY_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let dir = private_fixture();
    let (client, stop, worker) = sqlite_service(dir.path()).await;
    let database = "s30_schema_rpc";
    let drop =
        |snapshot: &p::ReadSnapshotResponse| view_step(snapshot, DropView(p::SchemaDropView {}));
    let create = |snapshot: &p::ReadSnapshotResponse, query: &str| {
        view_step(snapshot, CreateView(query.into()))
    };
    let params = |port, user| p::ConnectionParams {
        database: database.into(),
        ..maria_params(port, user)
    };
    let profile = client
        .profile("S30 proxied fixture", params(proxy, "s30_view_writer"))
        .await;
    let external_profile = client
        .profile(
            "S30 independent observer",
            params(direct, "s30_view_writer"),
        )
        .await;
    let reader_profile = client
        .profile("S30 limited fixture", params(direct, "s30_view_reader"))
        .await;
    let session = client.session(&profile).await;
    let observer = client
        .open(&external_profile, None)
        .await
        .unwrap()
        .session_id;
    let reader = client.session(&reader_profile).await;
    let read = |session, name| client.snapshot_target(session, view_target(database, name));
    sql(
        &client,
        &observer,
        "DROP VIEW IF EXISTS actual_view, view_ack_unknown, after_unknown, same_name",
    )
    .await;

    let absent = read(&session, "actual_view").await;
    assert_eq!(
        absent.actions["create_view"],
        p::SchemaAvailability::Available as i32
    );
    let denied = read(&reader, "actual_view").await;
    assert_eq!(
        denied.actions["create_view"],
        p::SchemaAvailability::PermissionDenied as i32
    );
    assert!(
        client
            .try_preview(
                &session,
                &id(),
                vec![create(&absent, "SELECT 1 /*! INTO OUTFILE 'unsafe' */")]
            )
            .await
            .is_err()
    );
    let native_rejection = client
        .preview(
            &session,
            &id(),
            vec![create(&absent, "SELECT missing FROM source")],
        )
        .await;
    let failed = client.apply(&session, &native_rejection).await.unwrap();
    assert_eq!(failed.steps[0].state, p::SchemaStepState::Rejected as i32);
    assert!(!read(&observer, "actual_view").await.exists);

    let plan = client
        .preview(
            &session,
            &id(),
            vec![create(&absent, "SELECT id FROM source")],
        )
        .await;
    assert!(
        plan.steps[0]
            .sql
            .starts_with("CREATE SQL SECURITY INVOKER VIEW ")
    );
    assert_eq!(
        plan.steps[0].concurrency_protection,
        p::SchemaConcurrencyProtection::NativeConflict as i32,
    );
    assert!(!read(&observer, "actual_view").await.exists);
    let saved = client.apply(&session, &plan).await.unwrap();
    assert_eq!(saved.state, p::SchemaOperationState::Succeeded as i32);
    let existing = read(&session, "actual_view").await;
    assert_eq!(saved.readback[0].fingerprint, existing.fingerprint);
    assert_eq!(read(&observer, "actual_view").await.columns[0].name, "id");
    assert!(
        existing
            .native_definition
            .as_deref()
            .unwrap()
            .contains("SQL SECURITY INVOKER")
    );
    assert!(
        client
            .try_preview(&session, &id(), vec![drop(&existing)])
            .await
            .is_err()
    );
    let change_plan = client
        .preview(
            &session,
            &id(),
            vec![view_step(
                &existing,
                AlterView("SELECT qty AS id FROM source".into()),
            )],
        )
        .await;
    assert_eq!(
        change_plan.atomicity,
        p::SchemaAtomicity::ImplicitCommit as i32
    );
    assert_eq!(
        change_plan.steps[0].concurrency_protection,
        p::SchemaConcurrencyProtection::Optimistic as i32,
    );
    assert!(change_plan.steps[0].sql.starts_with("ALTER "));
    let changed = client.apply(&session, &change_plan).await.unwrap();
    assert_eq!(changed.state, p::SchemaOperationState::Succeeded as i32);
    let latest = read(&observer, "actual_view").await;
    assert_ne!(latest.fingerprint, existing.fingerprint);
    assert_eq!(latest.fingerprint, changed.readback[0].fingerprint);
    assert!(latest.view_query.as_deref().unwrap().contains("`qty`"));

    let same_name = read(&session, "same_name").await;
    let contender = client
        .preview(
            &session,
            &id(),
            vec![create(&same_name, "SELECT id FROM source")],
        )
        .await;
    sql(
        &client,
        &observer,
        "CREATE VIEW same_name AS SELECT qty FROM source",
    )
    .await;
    let losing_create = client.apply(&session, &contender).await.unwrap();
    assert_name_conflict(&losing_create);
    assert_eq!(read(&observer, "same_name").await.columns[0].name, "qty");

    let absent = read(&session, "view_ack_unknown").await;
    let plan = client
        .preview(
            &session,
            &id(),
            vec![create(&absent, "SELECT id FROM source")],
        )
        .await;
    let unknown = client.apply(&session, &plan).await.unwrap();
    assert_eq!(unknown.state, p::SchemaOperationState::Unknown as i32);
    assert!(read(&observer, "view_ack_unknown").await.exists);
    let replacement = client.session(&profile).await;
    assert_eq!(
        receipt(&client, &replacement, &unknown.operation_id).await,
        unknown
    );
    assert_code(
        &client.apply(&replacement, &plan).await.unwrap_err(),
        "schema.stale",
    );
    let other = client.session(&external_profile).await;
    let next = read(&other, "after_unknown").await;
    let after_lost = client
        .preview(&other, &id(), vec![create(&next, "SELECT id FROM source")])
        .await;
    let after = client.apply(&other, &after_lost).await.unwrap();
    assert_eq!(after.state, p::SchemaOperationState::Succeeded as i32);
    assert!(read(&observer, "after_unknown").await.exists);
    assert_eq!(
        pending(&client, &other).await,
        Vec::<p::SchemaOperation>::new()
    );
    assert_eq!(
        pending(&client, &replacement).await,
        std::slice::from_ref(&unknown)
    );
    legacy_prepare(&client, &replacement).await;
    assert_eq!(
        receipt(&client, &replacement, &unknown.operation_id).await,
        unknown
    );
    stop.send(()).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires the S26 and S30-R2 MariaDB fixtures, reply-loss proxy and companion executable"]
// The same authenticated profile and journal must survive the actual process restart.
#[allow(clippy::too_many_lines)]
async fn mariadb_real_partial_loss_and_process_restart_allow_fresh_plans() {
    let (Ok(binary), Ok(direct), Ok(proxy)) = (
        std::env::var("SQARVO_SCHEMA_TEST_BACKEND"),
        std::env::var("SQARVO_SCHEMA_MARIA_PORT"),
        std::env::var("SQARVO_SCHEMA_PROXY_PORT"),
    ) else {
        panic!("Requires isolated S26/S30-R2 MariaDB, reply-loss proxy and companion executable");
    };
    let direct = direct.parse().unwrap();
    let proxy = proxy.parse().unwrap();
    let dir = private_fixture();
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
            maria_params(proxy, "s30r2_schema_writer"),
        )
        .await;
    let alias = client
        .profile(
            "Direct MariaDB fixture",
            maria_params(direct, "s30r2_schema_writer"),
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
    assert_eq!(
        partial.steps[1].error_code.as_deref(),
        Some("schema.name_conflict")
    );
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
    #[cfg(target_os = "linux")]
    let (journal, body) = {
        let journal =
            rusqlite::Connection::open(dir.path().join("data/sqarvo/schema/operations.sqlite"))
                .unwrap();
        let body = journal_body(&journal, &lost.operation_id).unwrap();
        (journal, body)
    };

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
        allow_duplicate_target: false,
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
    let related = client
        .snapshot(&other, "s26_schema_rpc", "ddl_ack_unknown")
        .await;
    assert_eq!(
        related.actions["create_index"],
        p::SchemaAvailability::Available as i32
    );
    let index = |snapshot: p::ReadSnapshotResponse, name: &str| p::SchemaDraftStep {
        snapshot_id: snapshot.snapshot_id,
        action: Some(p::schema_draft_step::Action::CreateIndex(
            p::SchemaCreateIndex {
                name: name.into(),
                columns: vec!["id".into()],
                unique: false,
            },
        )),
    };
    let fresh = client
        .preview(&other, &id(), vec![index(related, "r2_current_index")])
        .await;
    let same_target = client
        .snapshot(&rebound, "s26_schema_rpc", "ddl_ack_unknown")
        .await;
    let competing = client
        .preview(&rebound, &id(), vec![index(same_target, "r2_contender")])
        .await;
    sql(&client, &external, "LOCK TABLES ddl_ack_unknown READ").await;
    let apply = {
        let client = client.clone();
        let other = other.clone();
        let fresh = fresh.clone();
        tokio::spawn(async move { client.apply(&other, &fresh).await })
    };
    wait_for_running(&client, &other, &fresh.operation_id).await;
    assert_code(
        &client.apply(&rebound, &competing).await.unwrap_err(),
        "schema.conflict_busy",
    );
    sql(&client, &external, "UNLOCK TABLES").await;
    assert_eq!(
        apply.await.unwrap().unwrap().state,
        p::SchemaOperationState::Succeeded as i32
    );
    assert!(
        client
            .snapshot(&external, "s26_schema_rpc", "ddl_ack_unknown")
            .await
            .indexes
            .iter()
            .any(|index| index.name == "r2_current_index")
    );
    legacy_prepare(&client, &rebound).await;
    assert_recovery_retired(&client, &rebound, &recovered_id).await;
    assert_eq!(pending(&client, &rebound).await, records);
    assert_eq!(
        receipt(&client, &rebound, &unknown.operation_id).await,
        unknown
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        journal_body(&journal, &lost.operation_id).as_deref(),
        Some(body.as_str())
    );
    sql(
        &client,
        &external,
        "DROP TABLE ddl_ack_unknown, s26_first, s26_second, s26_after",
    )
    .await;
    restarted.kill().await.unwrap();
}
