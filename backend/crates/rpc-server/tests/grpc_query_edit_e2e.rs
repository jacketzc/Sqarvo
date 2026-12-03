//! Query edit provenance and guarded writes through actual UDS with SQLite and MariaDB.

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
    channel: Channel,
    token: AuthToken,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<sqarvo_common::Result<()>>,
}

impl Fixture {
    async fn new() -> Self {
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
        let services = Services::new(sessions, registry, queries, credential_store);
        let listener = LocalListener::bind_unix(&socket).expect("bind isolated UDS");
        let token = AuthToken::generate();
        let (shutdown, stop) = oneshot::channel();
        let task = tokio::spawn(serve(listener, token.clone(), services, async move {
            let _ = stop.await;
        }));
        let channel = Endpoint::from_static("http://[::]:50051")
            .timeout(Duration::from_secs(5))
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
