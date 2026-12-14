//! Opt-in Driver SPI fault checks for Proxy's disposable ODBC 18 fixtures.
#![cfg(feature = "odbc18")]

#[path = "native/common.rs"]
#[allow(dead_code)]
mod fixture;

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use fixture::Fixture;
use sqarvo_common::{ErrorCategory, ErrorCode, QueryId};
use sqarvo_driver_api::{
    BrowseOptions, ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest,
    IsolationLevel, NameMatch, ObjectFilter, ObjectKind, ObjectRef, PageRequest, QualifiedName,
    Secret, TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_sqlserver::SqlServerDriver;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const TRANSACTION: TransactionOptions = TransactionOptions {
    isolation: IsolationLevel::Unspecified,
    read_only: false,
};

fn config(fixture: &Fixture) -> (ConnectionParams, Secret) {
    (
        ConnectionParams {
            driver_id: DriverId::new("sqlserver").unwrap(),
            host: fixture.endpoint().ip().to_string(),
            port: fixture.port,
            database: Some(fixture.database.clone()),
            username: Some(fixture.user.clone()),
            credential_ref: None,
            tls: TlsMode::VerifyFull,
            tls_server_name: fixture.tls_name.clone(),
            properties: BTreeMap::new(),
        },
        Secret::new(fixture.password.clone()),
    )
}

async fn connect(fixture: &Fixture) -> Box<dyn DriverSession> {
    let (params, secret) = config(fixture);
    SqlServerDriver::new()
        .connect(&params, Some(&secret))
        .await
        .unwrap()
}

async fn observer(fixture: &Fixture) -> Box<dyn DriverSession> {
    connect(
        &fixture
            .observer()
            .expect("Proxy's separate DMV login is required"),
    )
    .await
}

fn query(sql: &str, rows: u32) -> ExecuteRequest {
    ExecuteRequest {
        query_id: QueryId::new(),
        sql: sql.into(),
        max_rows: Some(rows),
        timeout: Some(Duration::from_secs(20)),
    }
}

async fn execute(session: &dyn DriverSession, sql: &str) {
    session.execute(query(sql, 1)).await.unwrap();
}

async fn scalar(session: &dyn DriverSession, sql: &str) -> Value {
    let result = session.execute(query(sql, 1)).await.unwrap();
    let batch = result.first_batch.unwrap();
    assert_eq!(batch.rows.len(), 1);
    assert_eq!(batch.rows[0].len(), 1);
    assert!(!batch.has_more);
    batch.rows[0][0].value.clone()
}

async fn spid(session: &dyn DriverSession) -> i64 {
    let Value::Int(id) = scalar(session, "SELECT CAST(@@SPID AS int)").await else {
        panic!("expected an integer SQL Server session ID");
    };
    id
}

async fn assert_version(session: &dyn DriverSession) {
    let version = fixture::required("D04_SQLSERVER_VERSION");
    assert_eq!(
        scalar(
            session,
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))"
        )
        .await,
        Value::Text(version.clone())
    );
    println!("server_version={version}");
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture and DMV observer"]
async fn cancels_in_flight_fetch_on_an_open_stream() {
    let fixture = Fixture::load();
    let keeper = connect(&fixture).await;
    let reader = connect(&fixture).await;
    let writer = connect(&fixture).await;
    let observer = observer(&fixture).await;
    assert_version(&*reader).await;
    let target = spid(&*reader).await;
    let blocker = spid(&*writer).await;
    assert_ne!(target, blocker);

    // The keeper owns the global temporary table throughout both sessions' work.
    let table = format!("##d04_fetch_{}", uuid::Uuid::new_v4().simple());
    execute(
        &*keeper,
        &format!(
            "CREATE TABLE {table} (id int PRIMARY KEY CLUSTERED, payload varchar(1024) NOT NULL);
             WITH ids AS (SELECT 1 AS id UNION ALL SELECT id + 1 FROM ids WHERE id < 129)
             INSERT INTO {table} SELECT id, REPLICATE('x', 1024) FROM ids OPTION (MAXRECURSION 129);"
        ),
    )
    .await;
    let tx = writer.begin_transaction(TRANSACTION).await.unwrap();
    execute(
        &*writer,
        &format!("UPDATE {table} WITH (ROWLOCK) SET payload = REPLICATE('z', 1024) WHERE id = 129"),
    )
    .await;
    execute(&*reader, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").await;
    let request = query(
        &format!("SELECT id, payload FROM {table} WITH (ROWLOCK) ORDER BY id"),
        1,
    );
    let id = request.query_id;
    let first = timeout(Duration::from_secs(5), reader.execute(request))
        .await
        .expect("the initial batch must arrive with the last row still locked")
        .unwrap()
        .first_batch
        .unwrap();
    assert_eq!(first.rows.len(), 1);
    assert_eq!(first.rows[0][0].value, Value::Int(1));
    let cursor = first.next_cursor.as_deref().expect("open streaming cursor");

    let fetch = reader.fetch(&id, 0, Some(cursor), 128);
    tokio::pin!(fetch);
    assert!(
        timeout(Duration::from_millis(250), &mut fetch)
            .await
            .is_err()
    );
    let waiting = format!(
        "SELECT COUNT(*) FROM sys.dm_exec_requests
         WHERE session_id = {target} AND blocking_session_id = {blocker} AND wait_type LIKE N'LCK[_]%'"
    );
    assert_eq!(scalar(&*observer, &waiting).await, Value::Int(1));
    println!("fetch pending with server-side row lock wait");
    reader.cancel(&QueryId::new()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(250), &mut fetch)
            .await
            .is_err()
    );
    let (result, cancel) = timeout(Duration::from_secs(5), async {
        tokio::join!(&mut fetch, reader.cancel(&id))
    })
    .await
    .expect("fetch cancellation must settle while the writer still holds the lock");
    cancel.unwrap();
    assert_eq!(result.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    assert_eq!(scalar(&*observer, &waiting).await, Value::Int(0));
    reader.cancel(&id).await.unwrap();
    assert_eq!(
        reader
            .fetch(&id, 0, Some(cursor), 1)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QUERY_NOT_FOUND
    );
    assert_eq!(spid(&*reader).await, target);
    assert_eq!(spid(&*writer).await, blocker);
    writer.rollback_transaction(&tx).await.unwrap();
    keeper.close().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires the Proxy TLS fixture and the private Linux ODBC 18 client trust store"]
async fn rejects_unknown_ca_over_spi() {
    // A fresh process initializes ODBC/OpenSSL with an empty trust store. Both
    // phases use the exact same endpoint, hostname, credentials and TLS mode.
    const CHILD: &str = "D04_SQLSERVER_EMPTY_TRUST_CHILD";
    let fixture = Fixture::load();
    assert!(
        fixture.tls_name.is_some(),
        "the fixture DNS name is required"
    );
    let (params, secret) = config(&fixture);
    let result = SqlServerDriver::new()
        .test_connection(&params, Some(&secret))
        .await;
    if std::env::var_os(CHILD).is_some() {
        let error = result.unwrap_err();
        assert_eq!(error.code().as_str(), "sqlserver.tls_failed");
        assert!(
            !error.message().contains(secret.expose()),
            "TLS error leaked a secret"
        );
        println!("same certificate rejected after removing trusted roots");
        return;
    }
    let report = result.unwrap();
    assert!(report.reachable);
    let version = fixture::required("D04_SQLSERVER_VERSION");
    assert_eq!(report.server_version.as_deref(), Some(version.as_str()));
    println!("server_version={version}, verified fixture certificate with trusted roots");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "--nocapture",
            "rejects_unknown_ca_over_spi",
        ])
        .env(CHILD, "1")
        .env("SSL_CERT_FILE", "/dev/null")
        .env("SSL_CERT_DIR", "/dev/null")
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the empty-trust process did not reject the fixture certificate"
    );
}

#[tokio::test]
#[ignore = "requires Proxy's existing two-database probe fixture"]
async fn reads_same_named_objects_in_the_requested_database_and_schema() {
    const PRIMARY: &str = "sqarvo_test";
    const SECONDARY: &str = "sqarvo_test_b";
    let fixture = Fixture::load();
    let session = connect(&fixture).await;
    assert_version(&*session).await;
    let target = spid(&*session).await;
    let page = PageRequest {
        page_size: 2,
        page_token: None,
    };
    let filter = ObjectFilter {
        name: Some(NameMatch::Exact("probe".into())),
        kinds: vec![ObjectKind::Table],
    };
    let metadata = session.metadata().unwrap();
    let tables = session.table_data().unwrap();
    for current in [PRIMARY, SECONDARY] {
        session.use_catalog(current).await.unwrap();
        for (database, schema, label) in [
            (PRIMARY, "dbo", "primary database"),
            (PRIMARY, "sqarvo_fixture", "other schema"),
            (SECONDARY, "dbo", "other database"),
        ] {
            let parent = ObjectRef {
                session_id: session.session_id(),
                qualified_name: QualifiedName::new(Some(database.into()), None, schema),
                kind: ObjectKind::Schema,
            };
            let qualified = QualifiedName::new(Some(database.into()), Some(schema.into()), "probe");
            let objects = metadata
                .list_children_filtered(Some(parent), &filter, &page)
                .await
                .unwrap();
            assert_eq!(objects.items.len(), 1);
            assert_eq!(objects.items[0].qualified_name, qualified);
            let object = ObjectRef {
                session_id: session.session_id(),
                qualified_name: objects.items[0].qualified_name.clone(),
                kind: ObjectKind::Table,
            };
            let result = tables
                .browse(&object, &page, &BrowseOptions::default())
                .await
                .unwrap();
            assert_eq!(result.rows.len(), 1);
            assert_eq!(result.rows[0][0].value, Value::Int(1));
            assert_eq!(result.rows[0][1].value, Value::Text(label.into()));
            println!("current={current} target={database}.{schema}.probe label={label}");
        }
        assert_eq!(
            scalar(&*session, "SELECT DB_NAME()").await,
            Value::Text(current.into())
        );
        assert_eq!(spid(&*session).await, target);
    }
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture and DMV observer"]
async fn reports_unknown_commit_when_the_native_reply_is_lost() {
    let fixture = Fixture::load();
    let keeper = connect(&fixture).await;
    let observer = observer(&fixture).await;
    assert_version(&*keeper).await;
    let table = format!("##d04_commit_{}", uuid::Uuid::new_v4().simple());
    execute(
        &*keeper,
        &format!("CREATE TABLE {table} (marker int NOT NULL PRIMARY KEY)"),
    )
    .await;

    let listener = TcpListener::bind((*fixture.endpoint().ip(), 0))
        .await
        .unwrap();
    let mut proxied = fixture.clone();
    proxied.port = listener.local_addr().unwrap().port();
    let armed_spid = OnceLock::new();
    let commit = async {
        let client = connect(&proxied).await;
        let target = spid(&*client).await;
        assert_ne!(target, spid(&*keeper).await);
        let tx = client.begin_transaction(TRANSACTION).await.unwrap();
        execute(
            &*client,
            &format!("INSERT INTO {table} WITH (ROWLOCK) VALUES (173)"),
        )
        .await;
        assert_eq!(
            scalar(
                &*keeper,
                &format!("SELECT COUNT(*) FROM {table} WITH (READPAST, READCOMMITTEDLOCK)")
            )
            .await,
            Value::Int(0)
        );
        armed_spid.set(target).unwrap();
        let error = client.commit_transaction(&tx).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
        assert_eq!(error.category(), ErrorCategory::Unavailable);
        assert_eq!(
            client
                .execute(query("SELECT 1", 1))
                .await
                .unwrap_err()
                .code(),
            ErrorCode::SESSION_NOT_FOUND
        );
        assert_eq!(
            scalar(
                &*keeper,
                &format!("SELECT marker FROM {table} WITH (READCOMMITTEDLOCK)")
            )
            .await,
            Value::Int(173)
        );
        println!("SPI reported unknown outcome; independent session observed the committed marker");
    };
    let relay = async {
        let (mut downstream, _) = listener.accept().await.unwrap();
        let mut upstream = TcpStream::connect(fixture.endpoint()).await.unwrap();
        let (mut client_rx, mut client_tx) = downstream.split();
        let (mut server_rx, mut server_tx) = upstream.split();
        let receive = async {
            let mut buffer = vec![0; 16 * 1024];
            loop {
                let n = server_rx.read(&mut buffer).await.unwrap();
                assert_ne!(n, 0, "server disconnected before COMMIT was observed");
                if let Some(spid) = armed_spid.get() {
                    // The relay stays opaque to TLS. The last native batch on the
                    // server distinguishes COMMIT from the driver's preceding probe.
                    let batch = format!(
                        "SELECT COUNT(*) FROM sys.dm_exec_input_buffer({spid}, NULL)
                         WHERE LTRIM(RTRIM(event_info)) = N'COMMIT TRANSACTION'"
                    );
                    if scalar(&*observer, &batch).await == Value::Int(1) {
                        println!("server observed COMMIT TRANSACTION; dropping its reply");
                        return;
                    }
                }
                client_tx.write_all(&buffer[..n]).await.unwrap();
            }
        };
        tokio::select! {
            () = receive => {}
            _ = tokio::io::copy(&mut client_rx, &mut server_tx) => {
                panic!("client disconnected before COMMIT was observed");
            }
        }
    };
    timeout(Duration::from_secs(30), async {
        tokio::join!(commit, relay)
    })
    .await
    .expect("COMMIT dispatch, disconnect and independent read must all settle");
    keeper.close().await.unwrap();
}
