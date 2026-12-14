//! Query edit provenance and guarded writes through the production driver registry over UDS.

#![cfg(unix)]

use std::{path::PathBuf, sync::Arc, time::Duration};

use http::Uri;
use hyper_util::rt::TokioIo;
use sqarvo_connection::SessionManager;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{AuthToken, CredentialStore, MemoryCredentialStore, Secret};
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::auth::TOKEN_METADATA_KEY;
use sqarvo_rpc_server::proto::common::v1::{ColumnValue, ValueKind, column_value};
use sqarvo_rpc_server::proto::services::v1::{
    ApplyRowChangesRequest, ApplyRowChangesResponse, BeginTransactionRequest, ChangeOutcome,
    CloseQueryRequest, ColumnChange, ConnectRequest, ConnectResponse, ConnectionParams,
    DisconnectRequest, ExecuteQueryRequest, ExecuteQueryResponse, InsertRow, InsertRowsRequest,
    IsolationLevel, PrimaryKeyValue, RowDelete, RowKey, RowUpdate, TlsMode, TransactionRef,
    connection_service_client::ConnectionServiceClient, query_service_client::QueryServiceClient,
    table_data_service_client::TableDataServiceClient,
    transaction_service_client::TransactionServiceClient,
};
use sqarvo_rpc_server::{LocalListener, Services, serve};
use tempfile::TempDir;
use tokio::{net::UnixStream, sync::oneshot, task::JoinHandle};
use tonic::{
    Code, Request, Status,
    service::Interceptor,
    transport::{Channel, Endpoint},
};
use tower::service_fn;

struct Fixture {
    _directory: TempDir,
    database: PathBuf,
    credentials: Arc<MemoryCredentialStore>,
    sessions: Arc<SessionManager>,
    channel: Channel,
    token: AuthToken,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<sqarvo_common::Result<()>>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_timeout(Duration::from_secs(5)).await
    }

    async fn with_timeout(timeout: Duration) -> Self {
        let directory = tempfile::tempdir().expect("temporary database directory");
        let socket = directory.path().join("backend.sock");
        let database = directory.path().join("rows.db");
        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let credentials = Arc::new(MemoryCredentialStore::new());
        let credential_store: Arc<dyn CredentialStore> = credentials.clone();
        let sessions = Arc::new(SessionManager::with_credential_store(
            Arc::clone(&registry),
            Arc::clone(&credential_store),
        ));
        let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
        let services = Services::new(Arc::clone(&sessions), registry, queries, credential_store);
        let listener = LocalListener::bind_unix(&socket).expect("bind isolated UDS");
        let token = AuthToken::generate();
        let (shutdown, stop) = oneshot::channel();
        let task = tokio::spawn(serve(listener, token.clone(), services, async move {
            let _ = stop.await;
        }));
        let channel = Endpoint::from_static("http://[::]:50051")
            .timeout(timeout)
            .connect_with_connector(service_fn(move |_: Uri| {
                let socket = socket.clone();
                async move { UnixStream::connect(socket).await.map(TokioIo::new) }
            }))
            .await
            .expect("connect isolated UDS");
        Self {
            _directory: directory,
            database,
            credentials,
            sessions,
            channel,
            token,
            shutdown,
            task,
        }
    }

    fn auth(&self) -> impl Interceptor + Clone + use<> {
        let token = self.token.clone();
        move |mut request: Request<()>| {
            request.metadata_mut().insert(
                TOKEN_METADATA_KEY,
                token.expose().parse().expect("token metadata"),
            );
            Ok(request)
        }
    }

    async fn connect(&self) -> ConnectResponse {
        self.connect_with(ConnectionParams {
            driver_id: "sqlite".to_owned(),
            host: self.database.display().to_string(),
            ..Default::default()
        })
        .await
    }

    async fn connect_with(&self, params: ConnectionParams) -> ConnectResponse {
        ConnectionServiceClient::with_interceptor(self.channel.clone(), self.auth())
            .connect(ConnectRequest {
                schema_binding: None,
                params: Some(params),
                display_name: "query-edit-fixture".to_owned(),
            })
            .await
            .expect("connect fixture database")
            .into_inner()
    }

    async fn connect_postgresql(&self) -> ConnectResponse {
        let port = std::env::var("D03_PG_TEST_PORT").unwrap().parse().unwrap();
        assert_ne!(port, 5432);
        let ca = std::fs::read_to_string(std::env::var("D03_PG_TEST_CA").unwrap()).unwrap();
        let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
        let password = Secret::new(std::env::var("D03_PG_TEST_PASSWORD").unwrap());
        self.credentials.set(&reference, &password).unwrap();
        self.connect_with(ConnectionParams {
            driver_id: "postgresql".to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            database: "postgres".to_owned(),
            username: "d03_test".to_owned(),
            credential_ref: reference,
            tls_mode: TlsMode::VerifyFull as i32,
            tls_server_name: "localhost".to_owned(),
            properties: [("tls_ca_pem".to_owned(), ca)].into(),
        })
        .await
    }

    async fn connect_mariadb(&self, account: &str) -> ConnectResponse {
        let port = std::env::var("SQARVO_S23_MARIADB_PORT")
            .expect("synthetic MariaDB port")
            .parse::<u32>()
            .expect("valid loopback port");
        let secret = Secret::new(
            std::env::var(format!(
                "SQARVO_S23_MARIADB_{}_PASSWORD",
                account.to_ascii_uppercase()
            ))
            .expect("synthetic MariaDB credential"),
        );
        let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
        self.credentials
            .set(&reference, &secret)
            .expect("in-memory fixture credential");
        self.connect_with(ConnectionParams {
            driver_id: "mariadb".to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            database: "sqarvo_s23".to_owned(),
            username: format!("s23_{account}"),
            credential_ref: reference,
            tls_mode: TlsMode::Disabled as i32,
            ..Default::default()
        })
        .await
    }

    async fn query(
        &self,
        session: &ConnectResponse,
        sql: &str,
        max_rows: u32,
    ) -> ExecuteQueryResponse {
        QueryServiceClient::with_interceptor(self.channel.clone(), self.auth())
            .execute(ExecuteQueryRequest {
                session_id: session.session_id.clone(),
                sql: sql.to_owned(),
                max_rows_per_batch: max_rows,
                ..Default::default()
            })
            .await
            .unwrap_or_else(|error| panic!("fixture SQL {sql}: {error}"))
            .into_inner()
    }

    async fn close(&self, query: &ExecuteQueryResponse) {
        QueryServiceClient::with_interceptor(self.channel.clone(), self.auth())
            .close(CloseQueryRequest {
                query_id: query.query_id.clone(),
            })
            .await
            .expect("confirm SQLite query closed");
    }

    async fn apply(
        &self,
        request: ApplyRowChangesRequest,
    ) -> Result<ApplyRowChangesResponse, Status> {
        TableDataServiceClient::with_interceptor(self.channel.clone(), self.auth())
            .apply_row_changes(request)
            .await
            .map(tonic::Response::into_inner)
    }

    async fn finish(self, connections: &[ConnectResponse]) {
        let mut client =
            ConnectionServiceClient::with_interceptor(self.channel.clone(), self.auth());
        for connection in connections {
            client
                .disconnect(DisconnectRequest {
                    connection_id: connection.connection_id.clone(),
                })
                .await
                .expect("disconnect SQLite fixture");
        }
        self.shutdown.send(()).expect("stop listening");
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("bounded shutdown")
            .expect("test server joins")
            .expect("test server exits cleanly");
    }
}

fn edit_name(query: &ExecuteQueryResponse, new_name: &str) -> ApplyRowChangesRequest {
    let proof = query
        .edit_target
        .as_ref()
        .expect("driver-issued table and projection");
    let object = proof.object.clone().expect("table identity");
    let first = &query.rows[0].values;
    let original_values: Vec<_> = proof
        .columns
        .iter()
        .zip(first)
        .map(|(column, value)| ColumnChange {
            column: column.name.clone(),
            value: Some(value.clone()),
        })
        .collect();
    let key = proof
        .primary_key
        .iter()
        .map(|name| {
            let index = proof
                .columns
                .iter()
                .position(|column| column.name == *name)
                .expect("proof contains key");
            PrimaryKeyValue {
                column: name.clone(),
                value: Some(first[index].clone()),
            }
        })
        .collect();
    ApplyRowChangesRequest {
        session_id: object.session_id.clone(),
        object: Some(object),
        source_query_id: query.query_id.clone(),
        updates: vec![RowUpdate {
            key: Some(RowKey { values: key }),
            expected_rows_affected: 1,
            changes: vec![ColumnChange {
                column: "name".to_owned(),
                value: Some(text(new_name)),
            }],
            original_values,
        }],
        ..Default::default()
    }
}

fn text(value: &str) -> ColumnValue {
    ColumnValue {
        kind: ValueKind::Text as i32,
        value: Some(column_value::Value::TextValue(value.to_owned())),
        ..Default::default()
    }
}

async fn assert_name(fixture: &Fixture, connection: &ConnectResponse, name: &str) {
    let read = fixture
        .query(connection, "SELECT name FROM items WHERE id = 1", 10)
        .await;
    assert_eq!(read.rows[0].values[0].value, text(name).value);
}

async fn seed_items(fixture: &Fixture, connection: &ConnectResponse) {
    fixture
        .query(
            connection,
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            10,
        )
        .await;
    fixture
        .query(
            connection,
            "INSERT INTO items VALUES (1, 'original'), (2, 'second'), (3, 'third')",
            10,
        )
        .await;
}

#[tokio::test]
async fn sqlite_proves_direct_origins_and_requires_every_key_part() {
    let fixture = Fixture::new().await;
    let connection = fixture.connect().await;
    seed_items(&fixture, &connection).await;
    fixture
        .query(
            &connection,
            "CREATE TABLE pairs(a INTEGER, b INTEGER, name TEXT, PRIMARY KEY(a, b))",
            10,
        )
        .await;
    for sql in [
        "SELECT id, name FROM items",
        "SELECT * FROM items",
        "SELECT items.id AS key_alias, name FROM main.items",
    ] {
        let response = fixture.query(&connection, sql, 10).await;
        let proof = response.edit_target.expect("direct real origin");
        assert_eq!(
            proof
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        assert_eq!(proof.primary_key, ["id"]);
        assert!(proof.can_delete);
    }
    let projection = fixture
        .query(&connection, "SELECT b, a FROM pairs", 10)
        .await
        .edit_target
        .expect("composite");
    assert_eq!(projection.primary_key, ["a", "b"]);
    assert!(
        !projection.can_delete,
        "unread fields prevent guarded deletes"
    );
    for sql in [
        "SELECT id + 1 AS id, name FROM items",
        "SELECT name AS id FROM items",
        "SELECT name FROM items",
        "SELECT id, id FROM items",
        "SELECT id AS repeated, name AS repeated FROM items",
        "SELECT a, name FROM pairs",
        "SELECT DISTINCT id, name FROM items",
        "SELECT id, max(name) FROM items",
        "SELECT id, name FROM items; SELECT id, name FROM items",
        "SELECT x.id FROM items x JOIN items y ON x.id = y.id",
        "SELECT id FROM items UNION SELECT id FROM items",
        "SELECT id FROM items WHERE id IN (SELECT id FROM items)",
    ] {
        let response = fixture.query(&connection, sql, 10).await;
        assert!(response.edit_target.is_none(), "{sql}");
        fixture.close(&response).await;
    }
    fixture
        .query(&connection, "ATTACH DATABASE ':memory:' AS shadow", 10)
        .await;
    fixture
        .query(
            &connection,
            "CREATE TABLE shadow.items(id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            10,
        )
        .await;
    assert!(
        fixture
            .query(&connection, "SELECT * FROM shadow.items", 10)
            .await
            .edit_target
            .is_none()
    );
    assert_eq!(
        fixture
            .query(&connection, "SELECT * FROM main.items", 10)
            .await
            .edit_target
            .expect("main remains eligible")
            .object
            .expect("object")
            .catalog,
        "main"
    );
    fixture.query(&connection, "PRAGMA query_only=ON", 10).await;
    assert!(
        fixture
            .query(&connection, "SELECT * FROM items", 10)
            .await
            .edit_target
            .is_none()
    );
    fixture.finish(&[connection]).await;
}

#[tokio::test]
async fn sqlite_guarded_update_uses_original_composite_key() {
    let fixture = Fixture::new().await;
    let connection = fixture.connect().await;
    fixture
        .query(
            &connection,
            "CREATE TABLE pairs(a INTEGER, b INTEGER, name TEXT, PRIMARY KEY(a, b))",
            10,
        )
        .await;
    fixture
        .query(&connection, "INSERT INTO pairs VALUES (10, 20, 'pair')", 10)
        .await;
    let pair = fixture
        .query(&connection, "SELECT b, name, a FROM pairs", 10)
        .await;
    let mut changed_key = edit_name(&pair, "changed");
    changed_key.updates[0].changes.push(ColumnChange {
        column: "a".to_owned(),
        value: Some(ColumnValue {
            kind: ValueKind::Int64 as i32,
            value: Some(column_value::Value::Int64Value(30)),
            ..Default::default()
        }),
    });
    let applied = fixture
        .apply(changed_key)
        .await
        .expect("guarded composite key update");
    assert_eq!(applied.results[0].outcome, ChangeOutcome::Applied as i32);
    let independent = fixture.connect().await;
    let updated = fixture
        .query(
            &independent,
            "SELECT name FROM pairs WHERE a = 30 AND b = 20",
            10,
        )
        .await;
    assert_eq!(updated.rows[0].values[0].value, text("changed").value);
    let old_key = fixture
        .query(
            &independent,
            "SELECT * FROM pairs WHERE a = 10 AND b = 20",
            10,
        )
        .await;
    assert_eq!(old_key.rows, Vec::new());
    fixture.finish(&[connection, independent]).await;
}

#[tokio::test]
async fn sqlite_guard_checks_same_session_closed_cursor_conflicts_and_stale_schema() {
    let fixture = Fixture::new().await;
    let connection = fixture.connect().await;
    seed_items(&fixture, &connection).await;
    let independent = fixture.connect().await;
    let first = fixture.query(&connection, "SELECT * FROM items", 1).await;
    assert!(first.has_more, "only the first row was read");
    assert_eq!(first.rows.len(), 1);
    let valid = edit_name(&first, "applied");
    let mut wrong_session = valid.clone();
    wrong_session.session_id.clone_from(&independent.session_id);
    wrong_session
        .object
        .as_mut()
        .expect("source identity")
        .session_id
        .clone_from(&independent.session_id);
    assert!(
        fixture.apply(wrong_session).await.is_err(),
        "proof is bound to the physical session"
    );
    let mut wrong_table = valid.clone();
    wrong_table.object.as_mut().expect("source identity").name = "other".to_owned();
    assert!(
        fixture.apply(wrong_table).await.is_err(),
        "proof is bound to the table"
    );
    let error = fixture
        .apply(valid.clone())
        .await
        .expect_err("open cursor must block DML");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_name(&fixture, &independent, "original").await;
    fixture.close(&first).await;
    let committed = fixture.apply(valid).await.expect("closed query may apply");
    assert_eq!(committed.results[0].outcome, ChangeOutcome::Applied as i32);
    assert_name(&fixture, &independent, "applied").await;

    let stale = fixture
        .query(&connection, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    fixture
        .query(
            &independent,
            "UPDATE items SET name = 'external' WHERE id = 1",
            10,
        )
        .await;
    let conflicted = fixture
        .apply(edit_name(&stale, "must not overwrite"))
        .await
        .expect("conflict report");
    assert_eq!(
        conflicted.results[0].outcome,
        ChangeOutcome::Conflict as i32
    );
    assert_eq!(conflicted.total_rows_affected, 0);
    assert_name(&fixture, &independent, "external").await;

    let old_schema = fixture
        .query(&connection, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    fixture
        .query(&independent, "ALTER TABLE items ADD COLUMN note TEXT", 10)
        .await;
    assert!(
        fixture
            .apply(edit_name(&old_schema, "stale"))
            .await
            .is_err()
    );
    assert_name(&fixture, &independent, "external").await;

    let old_execution = fixture
        .query(&connection, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    fixture.query(&connection, "SELECT 42", 10).await;
    assert!(
        fixture
            .apply(edit_name(&old_execution, "expired"))
            .await
            .is_err()
    );
    assert_name(&fixture, &independent, "external").await;
    fixture.finish(&[connection, independent]).await;
}

#[tokio::test]
async fn sqlite_guarded_insert_and_delete_use_the_same_verified_target() {
    let fixture = Fixture::new().await;
    let connection = fixture.connect().await;
    let independent = fixture.connect().await;
    seed_items(&fixture, &connection).await;
    let reading = fixture
        .query(&connection, "SELECT * FROM items ORDER BY id", 1)
        .await;
    assert!(reading.has_more);
    let mut change = edit_name(&reading, "unused");
    let original = change.updates.pop().unwrap();
    change.deletes.push(RowDelete {
        key: original.key,
        original_values: original.original_values,
        expected_rows_affected: 1,
    });
    let insert = InsertRowsRequest {
        session_id: change.session_id.clone(),
        object: change.object.clone(),
        source_query_id: change.source_query_id.clone(),
        rows: vec![InsertRow {
            values: vec![ColumnChange {
                column: "name".to_owned(),
                value: Some(text("guarded new row")),
            }],
        }],
        ..Default::default()
    };
    let mut table =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    assert_eq!(
        table.insert_rows(insert.clone()).await.unwrap_err().code(),
        Code::FailedPrecondition
    );
    fixture.close(&reading).await;
    let added = table
        .insert_rows(insert)
        .await
        .expect("guarded insert after release")
        .into_inner();
    assert!(!added.rolled_back);
    assert_eq!(added.inserted_rows, 1);
    let deleted = fixture.apply(change).await.expect("guarded deletion");
    assert_eq!(deleted.results[0].outcome, ChangeOutcome::Applied as i32);
    let read = fixture
        .query(&independent, "SELECT name FROM items ORDER BY id", 10)
        .await;
    let names = read
        .rows
        .iter()
        .map(|row| row.values[0].value.clone())
        .collect::<Vec<_>>();
    assert!(!names.contains(&text("original").value));
    assert!(names.contains(&text("guarded new row").value));
    fixture.finish(&[connection, independent]).await;
}

#[tokio::test]
async fn sqlite_guarded_apply_preserves_explicit_commit_and_rollback() {
    let fixture = Fixture::new().await;
    let connection = fixture.connect().await;
    seed_items(&fixture, &connection).await;
    let independent = fixture.connect().await;
    let mut tx =
        TransactionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let transaction = tx
        .begin(BeginTransactionRequest {
            session_id: connection.session_id.clone(),
            isolation: IsolationLevel::Serializable as i32,
            read_only: false,
        })
        .await
        .expect("start explicit transaction")
        .into_inner();
    let query = fixture.query(&connection, "SELECT * FROM items", 1).await;
    let mut request = edit_name(&query, "transaction-only");
    fixture.close(&query).await;
    assert!(
        fixture.apply(request.clone()).await.is_err(),
        "transaction ID is required"
    );
    request.transaction_id = transaction.transaction_id.clone();
    let applied = fixture
        .apply(request)
        .await
        .expect("apply within active transaction");
    assert_eq!(applied.results[0].outcome, ChangeOutcome::Applied as i32);
    assert_name(&fixture, &independent, "original").await;
    tx.rollback(TransactionRef {
        transaction_id: transaction.transaction_id,
    })
    .await
    .expect("roll back explicit write");
    assert_name(&fixture, &independent, "original").await;
    let transaction = tx
        .begin(BeginTransactionRequest {
            session_id: connection.session_id.clone(),
            isolation: IsolationLevel::Serializable as i32,
            read_only: false,
        })
        .await
        .expect("start second explicit transaction")
        .into_inner();
    let query = fixture.query(&connection, "SELECT * FROM items", 1).await;
    let mut request = edit_name(&query, "committed");
    request
        .transaction_id
        .clone_from(&transaction.transaction_id);
    fixture.close(&query).await;
    let applied = fixture
        .apply(request)
        .await
        .expect("apply in second transaction");
    assert_eq!(applied.results[0].outcome, ChangeOutcome::Applied as i32);
    assert_name(&fixture, &independent, "original").await;
    tx.commit(TransactionRef {
        transaction_id: transaction.transaction_id,
    })
    .await
    .expect("commit explicit write");
    assert_name(&fixture, &independent, "committed").await;
    fixture.finish(&[connection, independent]).await;
}

async fn seed_mariadb(fixture: &Fixture, admin: &ConnectResponse) {
    for statement in [
        "DROP TABLE IF EXISTS sqarvo_s23.items, sqarvo_s23.pairs, sqarvo_s23_other.items",
        "CREATE TABLE items(id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) NOT NULL) ENGINE=InnoDB",
        "CREATE TABLE pairs(a INT, b INT, name VARCHAR(64), PRIMARY KEY(a,b)) ENGINE=InnoDB",
        "CREATE TABLE sqarvo_s23_other.items(id INT PRIMARY KEY, name VARCHAR(64) NOT NULL) ENGINE=InnoDB",
        "INSERT INTO items VALUES (1,'original'),(2,'second'),(3,'third')",
        "INSERT INTO pairs VALUES (10,20,'pair')",
        "INSERT INTO sqarvo_s23_other.items VALUES (1,'other database')",
        "GRANT UPDATE ON sqarvo_s23.items TO 's23_writer'@'127.0.0.1'",
        "GRANT UPDATE ON sqarvo_s23.pairs TO 's23_writer'@'127.0.0.1'",
    ] {
        fixture.query(admin, statement, 10).await;
    }
}

async fn maria_read_paths(fixture: &Fixture, writer: &ConnectResponse) {
    for statement in [
        "SELECT id, name FROM items",
        "SELECT * FROM items",
        "SELECT u.id AS key_alias, u.name FROM items u",
    ] {
        let response = fixture.query(writer, statement, 10).await;
        let proof = response.edit_target.expect("real native origins");
        assert_eq!(proof.columns[0].name, "id");
        assert_eq!(proof.primary_key, ["id"]);
        assert!(proof.can_delete);
    }
    for statement in [
        "SELECT id+1 AS id, name FROM items",
        "SELECT name AS id FROM items",
        "SELECT id, id FROM items",
        "SELECT id AS same, name AS same FROM items",
        "SELECT a, name FROM pairs",
        "SELECT DISTINCT id, name FROM items",
        "SELECT x.id FROM items x JOIN items y ON x.id=y.id",
    ] {
        let response = fixture.query(writer, statement, 10).await;
        assert!(response.edit_target.is_none(), "{statement}");
    }
    let other = fixture
        .query(writer, "SELECT * FROM sqarvo_s23_other.items", 10)
        .await;
    assert_eq!(
        other
            .edit_target
            .expect("qualified table")
            .object
            .expect("real table")
            .catalog,
        "sqarvo_s23_other"
    );
    assert_eq!(other.rows[0].values[1].value, text("other database").value);
}

async fn maria_cursor_and_conflict(
    fixture: &Fixture,
    writer: &ConnectResponse,
    admin: &ConnectResponse,
) {
    let reading = fixture.query(writer, "SELECT * FROM items", 1).await;
    assert!(reading.has_more);
    assert_eq!(reading.rows.len(), 1);
    let request = edit_name(&reading, "applied");
    assert_eq!(
        fixture
            .apply(request.clone())
            .await
            .expect_err("cursor still open")
            .code(),
        Code::FailedPrecondition
    );
    assert_name(fixture, admin, "original").await;
    fixture.close(&reading).await;
    // Advancing AUTO_INCREMENT does not invalidate an unchanged table definition.
    fixture
        .query(
            admin,
            "INSERT INTO items(name) VALUES ('unrelated row')",
            10,
        )
        .await;
    let first = fixture
        .apply(request)
        .await
        .expect("close unlocks same-session DML");
    assert_eq!(first.results[0].outcome, ChangeOutcome::Applied as i32);
    assert_name(fixture, admin, "applied").await;

    let original = fixture
        .query(writer, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    fixture
        .query(admin, "UPDATE items SET name = 'external' WHERE id = 1", 10)
        .await;
    let conflict = fixture
        .apply(edit_name(&original, "must not overwrite"))
        .await
        .expect("compare result");
    assert_eq!(conflict.total_rows_affected, 0);
    assert_eq!(conflict.results[0].outcome, ChangeOutcome::Conflict as i32);
    assert_name(fixture, admin, "external").await;

    let old_schema = fixture
        .query(writer, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    fixture
        .query(admin, "ALTER TABLE items ADD COLUMN note VARCHAR(32)", 10)
        .await;
    assert!(
        fixture
            .apply(edit_name(&old_schema, "stale target"))
            .await
            .is_err()
    );
    assert_name(fixture, admin, "external").await;
}

async fn maria_composite(fixture: &Fixture, writer: &ConnectResponse, admin: &ConnectResponse) {
    let original = fixture
        .query(writer, "SELECT b, name, a FROM pairs", 10)
        .await;
    let mut request = edit_name(&original, "changed");
    request.updates[0].changes.push(ColumnChange {
        column: "a".to_owned(),
        value: Some(ColumnValue {
            kind: ValueKind::Int64 as i32,
            value: Some(column_value::Value::Int64Value(30)),
            ..Default::default()
        }),
    });
    let result = fixture
        .apply(request)
        .await
        .expect("original composite key write");
    assert_eq!(result.results[0].outcome, ChangeOutcome::Applied as i32);
    let updated = fixture
        .query(admin, "SELECT name FROM pairs WHERE a=30 AND b=20", 10)
        .await;
    assert_eq!(updated.rows[0].values[0].value, text("changed").value);
}

async fn maria_transactions_and_revocation(
    fixture: &Fixture,
    writer: &ConnectResponse,
    admin: &ConnectResponse,
) {
    let mut tx =
        TransactionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    for (value, persist) in [("rolled back", false), ("committed", true)] {
        let transaction = tx
            .begin(BeginTransactionRequest {
                session_id: writer.session_id.clone(),
                isolation: IsolationLevel::ReadCommitted as i32,
                read_only: false,
            })
            .await
            .expect("start explicit MariaDB transaction")
            .into_inner();
        let reading = fixture.query(writer, "SELECT * FROM items", 1).await;
        assert!(reading.has_more);
        let mut update = edit_name(&reading, value);
        fixture.close(&reading).await;
        assert!(
            fixture.apply(update.clone()).await.is_err(),
            "requires real transaction ID"
        );
        update
            .transaction_id
            .clone_from(&transaction.transaction_id);
        let result = fixture
            .apply(update)
            .await
            .expect("write inside transaction");
        assert_eq!(result.results[0].outcome, ChangeOutcome::Applied as i32);
        assert_name(fixture, admin, "external").await;
        let transaction_ref = TransactionRef {
            transaction_id: transaction.transaction_id,
        };
        if persist {
            tx.commit(transaction_ref).await.expect("commit");
            assert_name(fixture, admin, "committed").await;
        } else {
            tx.rollback(transaction_ref).await.expect("roll back");
            assert_name(fixture, admin, "external").await;
        }
    }
    let editable = fixture
        .query(writer, "SELECT * FROM items WHERE id = 1", 10)
        .await;
    let prepared = edit_name(&editable, "must not write");
    fixture
        .query(
            admin,
            "REVOKE UPDATE ON sqarvo_s23.items FROM 's23_writer'@'127.0.0.1'",
            10,
        )
        .await;
    let denied = fixture
        .apply(prepared)
        .await
        .expect_err("server enforces current UPDATE privilege");
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert_name(fixture, admin, "committed").await;
}

#[tokio::test]
#[ignore = "requires the disposable S23 MariaDB loopback fixture"]
async fn mariadb_query_edit_provenance_and_guarded_writes() {
    let fixture = Fixture::new().await;
    let admin = fixture.connect_mariadb("admin").await;
    seed_mariadb(&fixture, &admin).await;
    let writer = fixture.connect_mariadb("writer").await;
    assert_ne!(writer.session_id, admin.session_id);
    maria_read_paths(&fixture, &writer).await;
    maria_cursor_and_conflict(&fixture, &writer, &admin).await;
    maria_composite(&fixture, &writer, &admin).await;
    maria_transactions_and_revocation(&fixture, &writer, &admin).await;
    fixture.finish(&[writer, admin]).await;
}

#[tokio::test]
async fn sqlite_table_action_invalidates_edit_proofs_on_another_session() {
    use sqarvo_rpc_server::proto::services::v1::{
        BrowseTableRequest, ExecuteTableActionRequest, TableAction,
    };

    let fixture = Fixture::new().await;
    let writer = fixture.connect().await;
    let editor = fixture.connect().await;
    seed_items(&fixture, &writer).await;
    let prior = fixture
        .query(&editor, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let old_query_update = edit_name(&prior, "bad-replacement");
    let mut old_browse_update = old_query_update.clone();
    old_browse_update.source_query_id.clear();

    let mut service =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let browse = BrowseTableRequest {
        object: old_browse_update.object.clone(),
        ..Default::default()
    };
    old_browse_update.browse_edit_proof = service
        .browse_table(browse.clone())
        .await
        .unwrap()
        .into_inner()
        .browse_edit_proof;
    assert_ne!(old_browse_update.browse_edit_proof, "");
    let mut old_insert = InsertRowsRequest {
        session_id: editor.session_id.clone(),
        object: browse.object.clone(),
        browse_edit_proof: old_browse_update.browse_edit_proof.clone(),
        rows: vec![InsertRow {
            values: vec![ColumnChange {
                column: "name".to_owned(),
                value: Some(text("stale insertion")),
            }],
        }],
        ..Default::default()
    };
    let mut source = old_query_update.object.clone().unwrap();
    source.session_id.clone_from(&writer.session_id);
    service
        .execute_table_action(ExecuteTableActionRequest {
            object: Some(source),
            action: TableAction::Empty as i32,
            acknowledge_risk: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // The replacement row deliberately reuses both the key and every value.
    fixture
        .query(&writer, "INSERT INTO items VALUES (1, 'original')", 10)
        .await;
    assert!(fixture.apply(old_query_update.clone()).await.is_err());
    assert!(fixture.apply(old_browse_update.clone()).await.is_err());
    assert!(service.insert_rows(old_insert.clone()).await.is_err());
    assert_name(&fixture, &writer, "original").await;
    let renewed = service
        .browse_table(browse)
        .await
        .unwrap()
        .into_inner()
        .browse_edit_proof;
    assert_ne!(renewed, old_browse_update.browse_edit_proof);
    assert!(fixture.apply(old_query_update).await.is_err());
    assert!(fixture.apply(old_browse_update.clone()).await.is_err());
    assert!(service.insert_rows(old_insert.clone()).await.is_err());
    old_browse_update.browse_edit_proof.clear();
    assert!(fixture.apply(old_browse_update.clone()).await.is_err());
    old_insert.browse_edit_proof.clear();
    assert!(service.insert_rows(old_insert).await.is_err());
    old_browse_update.browse_edit_proof = renewed;
    old_browse_update.updates[0].changes[0].value = Some(text("fresh browse"));
    fixture.apply(old_browse_update).await.unwrap();
    assert_name(&fixture, &writer, "fresh browse").await;
    let refreshed = fixture
        .query(&editor, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    fixture
        .apply(edit_name(&refreshed, "verified"))
        .await
        .unwrap();
    assert_name(&fixture, &writer, "verified").await;
    fixture.finish(&[writer, editor]).await;
}

#[tokio::test]
async fn sqlite_table_action_settles_after_rpc_waiter_disconnects() {
    use sqarvo_rpc_server::proto::services::v1::{ExecuteTableActionRequest, TableAction};

    let fixture = Fixture::new().await;
    let writer = fixture.connect().await;
    let editor = fixture.connect().await;
    seed_items(&fixture, &writer).await;
    let query = fixture
        .query(&editor, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let editor_object = edit_name(&query, "stale").object.unwrap();
    let mut source = editor_object.clone();
    source.session_id.clone_from(&writer.session_id);
    let independent = fixture
        .connect_with(ConnectionParams {
            driver_id: "sqlite".into(),
            host: fixture
                .database
                .with_file_name("independent.db")
                .display()
                .to_string(),
            ..Default::default()
        })
        .await;
    seed_items(&fixture, &independent).await;
    let observer = rusqlite::Connection::open(&fixture.database).unwrap();
    observer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let mut actions =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let waiter = tokio::spawn(async move {
        actions
            .execute_table_action(ExecuteTableActionRequest {
                object: Some(source),
                action: TableAction::Empty as i32,
                acknowledge_risk: true,
                ..Default::default()
            })
            .await
    });
    let id = editor.session_id.parse().unwrap();
    let handle = fixture.sessions.acquire(&id).await.unwrap();
    let query_id = query.query_id.parse().unwrap();
    let edited = sqarvo_driver_api::ObjectRef {
        session_id: id,
        kind: sqarvo_driver_api::ObjectKind::Table,
        qualified_name: sqarvo_driver_api::QualifiedName::new(Some("main".into()), None, "items"),
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Err(error) = handle.query_edit_target(&query_id, &edited, None) {
                assert_eq!(error.code().as_str(), "table_data.action_session_busy");
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("observe that the RPC owns the action lease");
    let live = fixture
        .query(&independent, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    fixture
        .apply(edit_name(&live, "independent during action"))
        .await
        .unwrap();
    assert_name(&fixture, &independent, "independent during action").await;
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    observer.execute_batch("COMMIT").unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let count: i64 = observer
                .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
                .unwrap();
            if count == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("read back the detached action on a separate connection");
    fixture.finish(&[writer, editor, independent]).await;
}

#[tokio::test]
#[ignore = "requires the disposable V07 MariaDB COMMIT acknowledgment proxy"]
#[allow(
    clippy::too_many_lines,
    reason = "One fixture observes the same proof across the native timeout"
)]
async fn unsettled_mariadb_action_leaves_independent_sqlite_database_writable() {
    use sqarvo_rpc_server::proto::services::v1::{
        BrowseTableRequest, ExecuteTableActionRequest, ObjectKind, ObjectRef,
        ResolveTableActionImpactRequest, TableAction, TableActionRelation,
    };
    let port = std::env::var("SQARVO_V07_MARIADB_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let proxy = std::env::var("SQARVO_V07_MARIADB_PROXY_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let fixture = Fixture::with_timeout(Duration::from_secs(52)).await;
    let params = |port, database: &str| ConnectionParams {
        driver_id: "mariadb".to_owned(),
        host: "127.0.0.1".to_owned(),
        port,
        database: database.to_owned(),
        username: "v07_fixture".to_owned(),
        tls_mode: TlsMode::Disabled as i32,
        ..Default::default()
    };
    let admin = fixture.connect_with(params(port, "mysql")).await;
    fixture
        .query(&admin, "CREATE DATABASE v07_scope_fixture", 10)
        .await;
    fixture
        .query(
            &admin,
            "CREATE TABLE v07_scope_fixture.rows_to_empty (id INT PRIMARY KEY) ENGINE=InnoDB",
            10,
        )
        .await;
    fixture
        .query(
            &admin,
            "INSERT INTO v07_scope_fixture.rows_to_empty VALUES (1)",
            10,
        )
        .await;
    let writer = fixture
        .connect_with(params(proxy, "v07_scope_fixture"))
        .await;
    let independent = fixture.connect().await;
    seed_items(&fixture, &independent).await;
    let mut service =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let read = fixture
        .query(&independent, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let mut change = edit_name(&read, "independent after timeout");
    change.source_query_id.clear();
    let page = service
        .browse_table(BrowseTableRequest {
            object: change.object.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!page.read_only);
    change.browse_edit_proof = page.browse_edit_proof;
    let request = ExecuteTableActionRequest {
        object: Some(ObjectRef {
            session_id: writer.session_id.clone(),
            catalog: "v07_scope_fixture".to_owned(),
            name: "rows_to_empty".to_owned(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        }),
        action: TableAction::Empty as i32,
        acknowledge_risk: true,
        ..Default::default()
    };
    let mut direct = request.object.clone().unwrap();
    direct.session_id.clone_from(&admin.session_id);
    let impact = service
        .resolve_table_action_impact(ResolveTableActionImpactRequest {
            target: request.object.clone(),
            editors: vec![direct, change.object.clone().unwrap()],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        impact.editors,
        [
            TableActionRelation::SameDomain as i32,
            TableActionRelation::DifferentDomain as i32
        ]
    );
    let unknown = service
        .execute_table_action(request.clone())
        .await
        .unwrap_err();
    assert_eq!(
        unknown.metadata().get("sqarvo-error-code").unwrap(),
        "table_data.action_outcome_unknown"
    );
    let mut original = request.object.unwrap();
    original.session_id.clone_from(&admin.session_id);
    let quarantined = service
        .browse_table(BrowseTableRequest {
            object: Some(original),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(quarantined.read_only);
    assert_eq!(quarantined.rows, Vec::new());
    fixture.apply(change).await.unwrap();
    assert_name(&fixture, &independent, "independent after timeout").await;
    fixture.finish(&[admin, independent]).await;
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "Keep the attached proof, replay, and independent readbacks in order"
)]
async fn sqlite_attached_table_proofs_follow_the_physical_target() {
    use sqarvo_rpc_server::proto::services::v1::{
        BrowseTableRequest, ExecuteTableActionRequest, ResolveTableActionImpactRequest,
        TableAction, TableActionRelation,
    };

    let fixture = Fixture::new().await;
    let writer = fixture.connect().await;
    seed_items(&fixture, &writer).await;
    let editor = fixture
        .connect_with(ConnectionParams {
            driver_id: "sqlite".into(),
            host: fixture
                .database
                .with_file_name("editor.db")
                .display()
                .to_string(),
            ..Default::default()
        })
        .await;
    seed_items(&fixture, &editor).await;
    fixture
        .query(
            &editor,
            &format!(
                "ATTACH '{}' AS peer",
                fixture.database.display().to_string().replace('\'', "''")
            ),
            10,
        )
        .await;

    let prior = fixture
        .query(&writer, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let mut update = edit_name(&prior, "stale edit");
    update.source_query_id.clear();
    update.session_id.clone_from(&editor.session_id);
    let target = update.object.clone().unwrap();
    let mut attached = target.clone();
    attached.session_id.clone_from(&editor.session_id);
    attached.catalog = "peer".to_owned();
    update.object = Some(attached.clone());
    let mut own_main = attached.clone();
    own_main.catalog = "main".to_owned();

    let mut service =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let impact = service
        .resolve_table_action_impact(ResolveTableActionImpactRequest {
            target: Some(target.clone()),
            editors: vec![attached.clone(), own_main],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        impact.editors,
        [
            TableActionRelation::SameDomain as i32,
            TableActionRelation::DifferentDomain as i32
        ]
    );

    let browse = BrowseTableRequest {
        object: Some(attached.clone()),
        ..Default::default()
    };
    update.browse_edit_proof = service
        .browse_table(browse.clone())
        .await
        .unwrap()
        .into_inner()
        .browse_edit_proof;
    assert_ne!(update.browse_edit_proof, "");
    let mut insert = InsertRowsRequest {
        session_id: editor.session_id.clone(),
        object: Some(attached),
        browse_edit_proof: update.browse_edit_proof.clone(),
        rows: vec![InsertRow {
            values: vec![ColumnChange {
                column: "name".into(),
                value: Some(text("new row")),
            }],
        }],
        ..Default::default()
    };
    service
        .execute_table_action(ExecuteTableActionRequest {
            object: Some(target),
            action: TableAction::Empty as i32,
            acknowledge_risk: true,
            ..Default::default()
        })
        .await
        .unwrap();
    fixture
        .query(&writer, "INSERT INTO items VALUES (1, 'original')", 10)
        .await;
    assert!(fixture.apply(update.clone()).await.is_err());
    assert!(service.insert_rows(insert.clone()).await.is_err());

    let fresh = service
        .browse_table(browse)
        .await
        .unwrap()
        .into_inner()
        .browse_edit_proof;
    assert_ne!(fresh, update.browse_edit_proof);
    assert!(fixture.apply(update.clone()).await.is_err());
    assert!(service.insert_rows(insert.clone()).await.is_err());

    update.browse_edit_proof.clone_from(&fresh);
    update.updates[0].changes[0].value = Some(text("fresh edit"));
    assert_eq!(
        fixture.apply(update).await.unwrap().results[0].outcome,
        ChangeOutcome::Applied as i32
    );
    insert.browse_edit_proof = fresh;
    let attached = insert.object.clone().unwrap();
    let attached_proof = insert.browse_edit_proof.clone();
    assert_eq!(
        service
            .insert_rows(insert)
            .await
            .unwrap()
            .into_inner()
            .inserted_rows,
        1
    );
    assert_name(&fixture, &writer, "fresh edit").await;
    assert_name(&fixture, &editor, "original").await;
    ConnectionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth())
        .disconnect(DisconnectRequest {
            connection_id: editor.connection_id,
        })
        .await
        .unwrap();
    let mut target = attached.clone();
    target.session_id.clone_from(&writer.session_id);
    target.catalog = "main".into();
    let impact = service
        .resolve_table_action_impact(ResolveTableActionImpactRequest {
            target: Some(target),
            editors: vec![attached],
            disconnected_query_ids: [(0, attached_proof)].into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(impact.editors, [TableActionRelation::SameDomain as i32]);
    fixture.finish(&[writer]).await;
}

#[tokio::test]
async fn disconnected_sqlite_query_impact_requires_the_original_proof() {
    use sqarvo_rpc_server::proto::services::v1::{
        ResolveTableActionImpactRequest, TableActionRelation,
    };

    let fixture = Fixture::new().await;
    let source = fixture.connect().await;
    seed_items(&fixture, &source).await;
    let result = fixture
        .query(&source, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let original = result.edit_target.unwrap().object.unwrap();

    let alias_path = fixture.database.with_file_name("alias.db");
    std::os::unix::fs::symlink(&fixture.database, &alias_path).unwrap();
    let params = |path: PathBuf| ConnectionParams {
        driver_id: "sqlite".to_owned(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let alias = fixture.connect_with(params(alias_path)).await;
    let peer = fixture
        .connect_with(params(fixture.database.with_file_name("peer.db")))
        .await;
    seed_items(&fixture, &peer).await;

    ConnectionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth())
        .disconnect(DisconnectRequest {
            connection_id: source.connection_id,
        })
        .await
        .unwrap();

    let mut service =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    for (connection, expected) in [
        (&alias, TableActionRelation::SameDomain),
        (&peer, TableActionRelation::DifferentDomain),
    ] {
        let mut target = original.clone();
        target.session_id.clone_from(&connection.session_id);
        let mut wrong_table = original.clone();
        wrong_table.name = "unrelated_table".to_owned();
        let relations = service
            .resolve_table_action_impact(ResolveTableActionImpactRequest {
                target: Some(target),
                editors: vec![
                    original.clone(),
                    original.clone(),
                    wrong_table,
                    original.clone(),
                ],
                disconnected_query_ids: [
                    (0, result.query_id.clone()),
                    (2, result.query_id.clone()),
                    (3, sqarvo_common::QueryId::new().to_string()),
                ]
                .into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner()
            .editors;
        assert_eq!(
            relations,
            [
                expected as i32,
                TableActionRelation::Unverified as i32,
                TableActionRelation::Unverified as i32,
                TableActionRelation::Unverified as i32,
            ]
        );
    }
    fixture.finish(&[alias, peer]).await;
}

fn assert_guarded_delete_was_not_dispatched(fixture: &Fixture) {
    let observer = rusqlite::Connection::open(&fixture.database).unwrap();
    let (id, name): (i64, String) = observer
        .query_row(
            "SELECT independent.id, items.name FROM independent CROSS JOIN items WHERE items.id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((id, name.as_str()), (1, "original"));
}

#[tokio::test]
async fn disconnected_sqlite_same_file_must_still_be_independent_at_dispatch() {
    use sqarvo_rpc_server::proto::services::v1::{
        DisconnectedTableActionEditor, ExecuteTableActionRequest, ResolveTableActionImpactRequest,
        TableAction, TableActionRelation,
    };

    let fixture = Fixture::new().await;
    let editor = fixture.connect().await;
    seed_items(&fixture, &editor).await;
    for sql in [
        "CREATE TABLE independent(id INTEGER PRIMARY KEY)",
        "INSERT INTO independent VALUES (1)",
        "CREATE TABLE parent(id INTEGER PRIMARY KEY, item INTEGER REFERENCES items(id) ON DELETE CASCADE)",
        "CREATE TABLE cascade_target(id INTEGER PRIMARY KEY)",
        "ALTER TABLE items ADD COLUMN owner INTEGER REFERENCES cascade_target(id) ON DELETE CASCADE",
        "CREATE TABLE trigger_source(id INTEGER PRIMARY KEY)",
        "CREATE TRIGGER side_effect AFTER DELETE ON trigger_source BEGIN DELETE FROM items; END",
    ] {
        fixture.query(&editor, sql, 10).await;
    }
    let query = fixture
        .query(&editor, "SELECT id, name FROM items", 10)
        .await;
    let source = query.edit_target.unwrap().object.unwrap();
    let writer = fixture.connect().await;
    ConnectionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth())
        .disconnect(DisconnectRequest {
            connection_id: editor.connection_id,
        })
        .await
        .unwrap();
    let target = |table: &str| {
        let mut target = source.clone();
        target.session_id.clone_from(&writer.session_id);
        target.name = table.into();
        target
    };
    let mut service =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    for (table, expected) in [
        ("ITEMS", TableActionRelation::SameDomain),
        ("parent", TableActionRelation::SameDomain),
        ("cascade_target", TableActionRelation::SameDomain),
        ("trigger_source", TableActionRelation::SameDomain),
        ("missing", TableActionRelation::SameDomain),
        ("independent", TableActionRelation::UnrelatedTable),
    ] {
        let reply = service
            .resolve_table_action_impact(ResolveTableActionImpactRequest {
                target: Some(target(table)),
                editors: vec![source.clone()],
                disconnected_query_ids: [(0, query.query_id.clone())].into(),
                action: TableAction::Empty as i32,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(reply.editors, [expected as i32], "{table}");
    }

    fixture.query(&writer, "CREATE TRIGGER new_dependency AFTER DELETE ON independent BEGIN DELETE FROM items; END", 10).await;
    // Issue both proofs after the DDL so schema generation is current.
    let live_editor = fixture.connect().await;
    let writer_result = fixture
        .query(&writer, "SELECT id, name FROM items WHERE id=1", 10)
        .await;
    let editor_result = fixture
        .query(&live_editor, "SELECT id, name FROM items WHERE id=2", 10)
        .await;
    let writer_edit = edit_name(&writer_result, "writer proof survived");
    let editor_edit = edit_name(&editor_result, "same-domain proof survived");
    let error = service
        .execute_table_action(ExecuteTableActionRequest {
            object: Some(target("independent")),
            action: TableAction::Empty as i32,
            acknowledge_risk: true,
            unrelated_editors: vec![DisconnectedTableActionEditor {
                object: Some(source),
                proof_id: query.query_id,
            }],
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.metadata().get("sqarvo-error-code").unwrap(),
        "table_data.action_impact_changed"
    );
    assert_guarded_delete_was_not_dispatched(&fixture);
    for edit in [writer_edit, editor_edit] {
        assert_eq!(
            fixture.apply(edit).await.unwrap().results[0].outcome,
            ChangeOutcome::Applied as i32
        );
    }
    assert_name(&fixture, &writer, "writer proof survived").await;
    fixture.finish(&[writer, live_editor]).await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn postgresql_completion_metadata_preserves_open_transaction() {
    use sqarvo_rpc_server::proto::services::v1::{
        GetColumnsRequest, ListNodesRequest, ObjectKind, ObjectRef,
        metadata_service_client::MetadataServiceClient,
    };

    let fixture = Fixture::new().await;
    let editor = fixture.connect_postgresql().await;
    let writer = fixture.connect_postgresql().await;
    let schema = format!("completion_{}", uuid::Uuid::new_v4().simple());
    let table = format!("{schema}.items");
    fixture
        .query(&writer, &format!("CREATE SCHEMA {schema}"), 10)
        .await;
    fixture
        .query(&writer, &format!("CREATE TABLE {table}(id bigint)"), 10)
        .await;
    let reference = |kind: ObjectKind, name: &str| ObjectRef {
        session_id: editor.session_id.clone(),
        catalog: "postgres".to_owned(),
        schema: if kind == ObjectKind::Table {
            schema.clone()
        } else {
            String::new()
        },
        name: name.to_owned(),
        kind: kind as i32,
    };
    let mut metadata =
        MetadataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let list = ListNodesRequest {
        parent: Some(reference(ObjectKind::Schema, &schema)),
        require_no_transaction: true,
        ..Default::default()
    };
    let columns = GetColumnsRequest {
        object: Some(reference(ObjectKind::Table, "items")),
        require_no_transaction: true,
    };
    assert!(
        metadata
            .list_nodes(list.clone())
            .await
            .unwrap()
            .into_inner()
            .nodes
            .iter()
            .any(|node| node.display_name == "items")
    );
    assert_eq!(
        metadata
            .get_columns(columns.clone())
            .await
            .unwrap()
            .into_inner()
            .columns
            .len(),
        1
    );

    fixture
        .query(&editor, "BEGIN ISOLATION LEVEL REPEATABLE READ", 10)
        .await;
    for status in [
        metadata.list_nodes(list).await.unwrap_err(),
        metadata.get_columns(columns).await.unwrap_err(),
    ] {
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(
            status.metadata().get("sqarvo-error-code").unwrap(),
            "transaction.already_active"
        );
    }
    fixture
        .query(&writer, &format!("INSERT INTO {table} VALUES (42)"), 10)
        .await;
    let first_read = fixture
        .query(&editor, &format!("SELECT id FROM {table}"), 10)
        .await;
    assert_eq!(
        first_read.rows[0].values[0].value,
        Some(column_value::Value::Int64Value(42))
    );
    fixture.close(&first_read).await;
    fixture.query(&editor, "ROLLBACK", 10).await;
    fixture
        .query(&writer, &format!("DROP SCHEMA {schema} CASCADE"), 10)
        .await;
    fixture.finish(&[editor, writer]).await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
#[allow(clippy::too_many_lines)] // Both rekey paths deliberately reuse the same stale page.
async fn postgresql_browse_proof_cannot_reauthorise_a_reused_key() {
    use sqarvo_rpc_server::proto::services::v1::{BrowseTableRequest, ObjectKind, ObjectRef};

    let fixture = Fixture::new().await;
    let editor = fixture.connect_postgresql().await;
    let writer = fixture.connect_postgresql().await;
    let schema = format!("d03_browse_rpc_{}", uuid::Uuid::new_v4().simple());
    let table = format!("{schema}.items");
    fixture
        .query(&writer, &format!("CREATE SCHEMA {schema}"), 10)
        .await;
    fixture.query(&writer, &format!(
        "CREATE TABLE {table} (id int GENERATED ALWAYS AS (qty * 10) STORED PRIMARY KEY, qty int, name text)"
    ), 10).await;
    fixture
        .query(
            &writer,
            &format!(
                "INSERT INTO {table} (qty, name) VALUES (1, 'A'), (2, 'B'), (3, 'C'), (4, 'D')"
            ),
            10,
        )
        .await;
    let object = ObjectRef {
        session_id: editor.session_id.clone(),
        catalog: "postgres".to_owned(),
        schema: schema.clone(),
        name: "items".to_owned(),
        kind: ObjectKind::Table as i32,
    };
    let mut data =
        TableDataServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let browse = BrowseTableRequest {
        object: Some(object.clone()),
        ..Default::default()
    };
    let page = data
        .browse_table(browse.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(page.rows.len(), 4);
    assert!(!page.read_only && !page.browse_edit_proof.is_empty());
    let value = |number| ColumnValue {
        kind: ValueKind::Int64 as i32,
        value: Some(column_value::Value::Int64Value(number)),
        ..Default::default()
    };
    let key = |id| {
        Some(RowKey {
            values: vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: Some(value(id)),
            }],
        })
    };
    let change_qty = |id, qty| RowUpdate {
        key: key(id),
        changes: vec![ColumnChange {
            column: "qty".to_owned(),
            value: Some(value(qty)),
        }],
        expected_rows_affected: 1,
        ..Default::default()
    };
    let submission = |proof: &str| ApplyRowChangesRequest {
        session_id: editor.session_id.clone(),
        object: Some(object.clone()),
        browse_edit_proof: proof.to_owned(),
        ..Default::default()
    };
    let deletion = |proof: &str, id| ApplyRowChangesRequest {
        deletes: vec![RowDelete {
            key: key(id),
            expected_rows_affected: 1,
            ..Default::default()
        }],
        ..submission(proof)
    };
    let late = deletion(&page.browse_edit_proof, 10);
    let first = fixture
        .apply(ApplyRowChangesRequest {
            updates: vec![change_qty(10, 5), change_qty(20, 1)],
            ..submission(&page.browse_edit_proof)
        })
        .await
        .unwrap();
    assert_eq!(first.results.len(), 2);
    assert!(
        first
            .results
            .iter()
            .all(|row| row.refreshed_browse_row.is_some())
    );
    assert_ne!(first.browse_edit_proof, "");
    assert_ne!(first.browse_edit_proof, page.browse_edit_proof);
    assert_eq!(
        fixture.apply(late).await.unwrap_err().code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        fixture.apply(deletion("", 10)).await.unwrap_err().code(),
        Code::FailedPrecondition
    );

    fixture
        .query(&writer, &format!("DELETE FROM {table} WHERE id = 30"), 10)
        .await;
    let update = fixture
        .apply(ApplyRowChangesRequest {
            updates: vec![change_qty(50, 3)],
            ..submission(&first.browse_edit_proof)
        })
        .await
        .unwrap();
    assert_eq!(update.results[0].outcome, ChangeOutcome::Applied as i32);
    assert!(update.results[0].refreshed_browse_row.is_none());
    fixture
        .query(&writer, &format!("DELETE FROM {table} WHERE id = 30"), 10)
        .await;

    let second_owner = fixture
        .apply(ApplyRowChangesRequest {
            updates: vec![change_qty(40, 3)],
            ..submission(&update.browse_edit_proof)
        })
        .await
        .unwrap();
    assert_eq!(
        second_owner.results[0].outcome,
        ChangeOutcome::Applied as i32
    );
    assert!(second_owner.results[0].refreshed_browse_row.is_none());
    assert_eq!(
        fixture
            .apply(deletion(&second_owner.browse_edit_proof, 30))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );

    let result = fixture
        .query(
            &writer,
            &format!("SELECT name FROM {table} ORDER BY id"),
            10,
        )
        .await;
    assert_eq!(
        result
            .rows
            .iter()
            .map(|row| &row.values[0])
            .collect::<Vec<_>>(),
        [&text("B"), &text("D")]
    );
    let reloaded = data.browse_table(browse).await.unwrap().into_inner();
    let deleted = fixture
        .apply(deletion(&reloaded.browse_edit_proof, 30))
        .await
        .unwrap();
    assert_eq!(deleted.results[0].outcome, ChangeOutcome::Applied as i32);
    fixture
        .query(&writer, &format!("DROP SCHEMA {schema} CASCADE"), 10)
        .await;
    fixture.finish(&[editor, writer]).await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn postgresql_query_edit_contention_through_uds() {
    let fixture = Fixture::with_timeout(Duration::from_secs(20)).await;
    let first = fixture.connect_postgresql().await;
    let second = fixture.connect_postgresql().await;
    let observer = fixture.connect_postgresql().await;
    let schema = format!("d03_qe_rpc_{}", uuid::Uuid::new_v4().simple());
    let name = format!("{schema}.items");
    fixture
        .query(&first, &format!("CREATE SCHEMA {schema}"), 10)
        .await;
    fixture
        .query(
            &first,
            &format!(
                "CREATE TABLE {name} (tenant int, id int, name text, PRIMARY KEY (tenant, id))"
            ),
            10,
        )
        .await;
    fixture
        .query(
            &first,
            &format!("INSERT INTO {name} VALUES (7, 11, 'original')"),
            10,
        )
        .await;

    let mut txn =
        TransactionServiceClient::with_interceptor(fixture.channel.clone(), fixture.auth());
    let txn_id = txn
        .begin(BeginTransactionRequest {
            session_id: first.session_id.clone(),
            isolation: IsolationLevel::ReadCommitted as i32,
            read_only: false,
        })
        .await
        .unwrap()
        .into_inner()
        .transaction_id;
    let pid = fixture
        .query(&second, "SELECT pg_catalog.pg_backend_pid()", 10)
        .await;
    let Some(column_value::Value::Int64Value(pid)) = pid.rows[0].values[0].value else {
        panic!("expected native backend PID");
    };

    let sql = format!("SELECT tenant, id, name FROM {name}");
    let read_a = fixture.query(&first, &sql, 10).await;
    let read_b = fixture.query(&second, &sql, 10).await;
    let mut write_a = edit_name(&read_a, "first");
    write_a.transaction_id.clone_from(&txn_id);
    let write_b = edit_name(&read_b, "second");
    assert_eq!(
        read_a.edit_target.as_ref().unwrap().primary_key,
        ["tenant", "id"]
    );
    assert_eq!(
        fixture.apply(write_a).await.unwrap().results[0].outcome,
        ChangeOutcome::Applied as i32
    );

    let wait_sql = format!(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_stat_activity WHERE pid = {pid} AND wait_event_type = 'Lock' AND strpos(query, 'SHARE UPDATE EXCLUSIVE') > 0)"
    );
    let waiting = async {
        loop {
            let response = fixture.query(&observer, &wait_sql, 10).await;
            if response.rows[0].values[0].value == Some(column_value::Value::BoolValue(true)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    {
        let mut pending = std::pin::pin!(fixture.apply(write_b));
        tokio::select! {
            result = &mut pending => panic!("second edit settled before the first transaction: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(8), waiting) => result.expect("native relation lock"),
        }
        txn.commit(TransactionRef {
            transaction_id: txn_id,
        })
        .await
        .unwrap();
        assert_eq!(
            pending.await.unwrap().results[0].outcome,
            ChangeOutcome::Conflict as i32
        );
    }
    assert_eq!(
        fixture
            .query(&observer, &format!("SELECT name FROM {name}"), 10)
            .await
            .rows[0]
            .values[0],
        text("first")
    );
    fixture
        .query(&observer, &format!("DROP SCHEMA {schema} CASCADE"), 10)
        .await;
    fixture.finish(&[first, second, observer]).await;
}
