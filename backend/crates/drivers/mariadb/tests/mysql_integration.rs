//! Live MySQL SPI tests. Run with a disposable loopback instance, schemas
//! `sqarvo_d02` and `sqarvo_d02_other`, and a `d02_fixture` account with privileges
//! on those schemas and `PROCESS` for `InnoDB` identity checks. Run with
//! `cargo test -p sqarvo-driver-mariadb --test mysql_integration -- --ignored --nocapture`.
//! `SQARVO_TEST_MYSQL_PORT`, `SQARVO_TEST_MYSQL_PASSWORD`, `SQARVO_TEST_MYSQL_CA`,
//! `SQARVO_TEST_MYSQL_SERIES` (8.0 or 8.4) and `SQARVO_TEST_MYSQL_NO_TLS_PORT`
//! refer to synthetic credentials, a CA for mysql.d02.test, and isolated ports.

use std::collections::BTreeMap;
use std::time::Duration;

use sqarvo_common::QueryId;
use sqarvo_driver_api::ddl::{Action, Column, ColumnType as DdlType};
use sqarvo_driver_api::metadata::MetadataRead;
use sqarvo_driver_api::schema::{
    Atomicity, Availability, ConcurrencyProtection, ExecutionPolicy, Outcome, SchemaKind,
    SchemaTarget, StepState,
};
use sqarvo_driver_api::table_action::TableAction;
use sqarvo_driver_api::{
    BrowseOptions, ColumnChange, ColumnDefault, ColumnType, ConnectionParams, Decimal, Driver,
    DriverId, DriverSession, ExecuteRequest, ExecutionStart, Filter, FilterCondition,
    FilterOperator, InsertOutcome, InsertRow, InsertRowsRequest, IsolationLevel, ObjectKind,
    ObjectRef, PageRequest, ParameterizedExecuteRequest, QualifiedName, QueryWriteGuard, Row,
    RowChange, RowChangeCancel, RowChangeRequest, RowKey, Secret, SortDirection, SortKey, TlsMode,
    TransactionOptions, Value,
};
use sqarvo_driver_mariadb::{MYSQL_DRIVER_ID, MariaDbDriver, error};

const DB: &str = "sqarvo_d02";
const OTHER_DB: &str = "sqarvo_d02_other";
const SERVER_NAME: &str = "mysql.d02.test";
const DECIMAL: &str = "12345678901234567890123456789012345.987654321098765432109876543210";

fn fixture_port(var: &str) -> u16 {
    std::env::var(var)
        .unwrap_or_else(|_| panic!("missing disposable MySQL fixture port {var}"))
        .parse()
        .expect("valid fixture port")
}

fn fixture() -> (ConnectionParams, Secret) {
    let ca = std::env::var("SQARVO_TEST_MYSQL_CA").expect("fixture CA");
    let password = std::env::var("SQARVO_TEST_MYSQL_PASSWORD").expect("fixture password");
    (
        ConnectionParams {
            driver_id: DriverId::new(MYSQL_DRIVER_ID).unwrap(),
            host: "127.0.0.1".into(),
            port: fixture_port("SQARVO_TEST_MYSQL_PORT"),
            database: Some(DB.into()),
            username: Some("d02_fixture".into()),
            credential_ref: None,
            tls: TlsMode::VerifyFull,
            tls_server_name: Some(SERVER_NAME.into()),
            properties: BTreeMap::from([("ssl_ca".into(), ca)]),
        },
        Secret::new(password),
    )
}

async fn session() -> Box<dyn DriverSession> {
    let (params, secret) = fixture();
    MariaDbDriver::mysql()
        .connect(&params, Some(&secret))
        .await
        .unwrap()
}

fn request(sql: &str) -> ExecuteRequest {
    ExecuteRequest {
        query_id: QueryId::new(),
        sql: sql.into(),
        max_rows: Some(32),
        timeout: None,
    }
}

async fn execute(session: &dyn DriverSession, sql: &str) -> ExecutionStart {
    session
        .execute(request(sql))
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
}

async fn rows(session: &dyn DriverSession, sql: &str) -> Vec<Row> {
    execute(session, sql).await.first_batch.unwrap().rows
}

fn object(session: &dyn DriverSession, catalog: &str, name: &str) -> ObjectRef {
    ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(Some(catalog.into()), None, name),
        kind: ObjectKind::Table,
    }
}

#[tokio::test]
#[ignore = "requires disposable MySQL with caching_sha2_password, a fixture CA and a plaintext listener"]
async fn mysql_identity_authentication_and_tls() {
    let (mut config, secret) = fixture();
    let driver = MariaDbDriver::mysql();
    assert_eq!(driver.descriptor().id.as_str(), "mysql");
    assert_eq!(driver.descriptor().display_name, "MySQL");
    let report = driver
        .test_connection(&config, Some(&secret))
        .await
        .unwrap();
    let version = report.server_version.unwrap();
    let series = std::env::var("SQARVO_TEST_MYSQL_SERIES").expect("expected server series");
    assert!(version.starts_with(&format!("{series}.")), "{version}");
    println!("MySQL server version {version}");
    assert_eq!(report.warnings.len(), 0);

    let connection = driver.connect(&config, Some(&secret)).await.unwrap();
    let row = rows(&*connection, "SHOW SESSION STATUS LIKE 'Ssl_cipher'").await;
    assert!(matches!(&row[0][1].value, Value::Text(cipher) if !cipher.is_empty()));
    connection.close().await.unwrap();

    let bad_password = Secret::new("invalid-fixture-password".to_owned());
    assert_eq!(
        driver
            .test_connection(&config, Some(&bad_password))
            .await
            .unwrap_err()
            .code(),
        error::AUTH_FAILED,
    );
    config.tls_server_name = Some("wrong.d02.test".into());
    assert!(
        driver
            .test_connection(&config, Some(&secret))
            .await
            .is_err()
    );
    config.tls_server_name = Some(SERVER_NAME.into());
    config.properties.clear();
    assert!(
        driver
            .test_connection(&config, Some(&secret))
            .await
            .is_err()
    );

    config.driver_id = DriverId::new("mariadb").unwrap();
    config.tls = TlsMode::Required;
    config.tls_server_name = None;
    let mismatch = MariaDbDriver::new()
        .test_connection(&config, Some(&secret))
        .await
        .unwrap_err();
    assert_eq!(mismatch.code().as_str(), "driver.server_mismatch");

    config.driver_id = DriverId::new(MYSQL_DRIVER_ID).unwrap();
    config.port = fixture_port("SQARVO_TEST_MYSQL_NO_TLS_PORT");
    for tls in [TlsMode::Unspecified, TlsMode::Preferred, TlsMode::Required] {
        config.tls = tls;
        assert!(
            driver
                .test_connection(&config, Some(&secret))
                .await
                .is_err()
        );
    }
    config.tls = TlsMode::Disabled;
    // Exercise the uncached RSA exchange for caching_sha2_password on the
    // isolated plaintext listener before any successful connection caches it.
    let plain = driver.connect(&config, Some(&secret)).await.unwrap();
    let row = rows(&*plain, "SHOW SESSION STATUS LIKE 'Ssl_cipher'").await;
    assert_eq!(row[0][1].value, Value::Text(String::new()));
    plain.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
#[allow(clippy::too_many_lines)] // Compare protocol data and catalog metadata on one table.
async fn mysql_native_types_and_inspector() {
    let session = session().await;
    execute(&*session, "DROP TABLE IF EXISTS metadata_native").await;
    execute(&*session, "DROP TABLE IF EXISTS metadata_parent").await;
    execute(
        &*session,
        "CREATE TABLE metadata_parent (id INT PRIMARY KEY) ENGINE=InnoDB",
    )
    .await;
    execute(&*session, "INSERT INTO metadata_parent VALUES (1)").await;
    execute(
        &*session,
        "CREATE TABLE metadata_native (
        id BIGINT UNSIGNED PRIMARY KEY, amount DECIMAL(65,30), flags BIT(9),
        payload JSON, label VARCHAR(20) DEFAULT 'NULL',
        empty_text VARCHAR(20) DEFAULT '', nullable_text VARCHAR(20) DEFAULT NULL,
        stamp DATETIME(6), duration TIME(6), parent_id INT,
        computed INT GENERATED ALWAYS AS (CHAR_LENGTH(label)) VIRTUAL,
        CONSTRAINT ck_amount CHECK (amount >= 0) NOT ENFORCED,
        CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES metadata_parent(id),
        KEY expr_label ((lower(label))) INVISIBLE
    ) ENGINE=InnoDB",
    )
    .await;
    let start = execute(
        &*session,
        &format!(
            "INSERT INTO metadata_native (id,amount,flags,payload,stamp,duration,parent_id)
         VALUES (18446744073709551615,{DECIMAL},b'100000001',JSON_OBJECT('ok', TRUE),
                 '2025-03-01 00:00:00','-49:00:02.123456',1)"
        ),
    )
    .await;
    assert_eq!(start.statements[0].rows_affected, Some(1));

    let table = object(&*session, DB, "metadata_native");
    let metadata = session.metadata().unwrap();
    let catalog = ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(None, None, DB),
        kind: ObjectKind::Catalog,
    };
    let objects = metadata
        .list_children_filtered(
            Some(catalog),
            &sqarvo_driver_api::ObjectFilter {
                name: Some(sqarvo_driver_api::NameMatch::Exact(
                    "metadata_native".into(),
                )),
                kinds: vec![ObjectKind::Table],
            },
            &PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(objects.items.len(), 1);
    assert_eq!(objects.items[0].qualified_name, table.qualified_name);
    let read = MetadataRead::new(QueryId::new());
    let description = metadata.describe_columns(&table, &read).await.unwrap();
    assert_eq!(description[3].column.column_type, ColumnType::Json);
    assert_eq!(
        description[4].column.default_value,
        ColumnDefault::Expression("'NULL'".into())
    );
    assert_eq!(
        description[5].column.default_value,
        ColumnDefault::Expression("''".into())
    );
    assert_eq!(description[6].column.default_value, ColumnDefault::Null);
    assert_eq!(description[10].generated, Some(true));
    assert!(
        description[10]
            .generation_expression
            .as_deref()
            .unwrap()
            .contains("char_length")
    );
    let index = metadata.index_details(&table, &read).await.unwrap();
    let expression = index.iter().find(|item| item.name == "expr_label").unwrap();
    assert_eq!(expression.parts[0].kind, "expression");
    assert!(
        expression.parts[0]
            .name
            .as_deref()
            .unwrap()
            .contains("lower")
    );
    let constraints = metadata.table_constraints(&table, &read).await.unwrap();
    let check = constraints
        .constraints
        .iter()
        .find(|item| item.name.as_deref() == Some("ck_amount"))
        .unwrap();
    assert!(
        check
            .check_expression
            .as_deref()
            .unwrap()
            .contains("amount")
    );
    assert_eq!(constraints.foreign_keys.len(), 1);
    let ddl = metadata.native_table_ddl(&table, &read).await.unwrap();
    assert_eq!(ddl.dialect, "mysql");
    assert!(ddl.complete);
    assert!(ddl.ddl.unwrap().text.contains("INVISIBLE"));

    let snapshot = session
        .schema_snapshot(target(SchemaKind::Table, "metadata_native"))
        .await
        .unwrap();
    assert_eq!(snapshot.primary_key, ["id"]);
    let functional = snapshot
        .indexes
        .iter()
        .find(|item| item.name == "expr_label")
        .unwrap();
    assert_eq!(functional.properties["visible"], "NO");
    assert!(functional.parts[0].properties["expression"].contains("lower"));
    let check = snapshot
        .constraints
        .iter()
        .find(|item| item.name.as_deref() == Some("ck_amount"))
        .unwrap();
    assert_eq!(check.properties["enforced"], "NO");

    let query = rows(
        &*session,
        "SELECT id, amount, flags, payload, stamp, duration FROM metadata_native",
    )
    .await;
    let row = &query[0];
    assert_eq!(row[0].value, Value::UInt(u64::MAX));
    assert!(matches!(&row[1].value, Value::Decimal(value) if value.to_string() == DECIMAL));
    assert_eq!(row[2].value, Value::Bytes(vec![1, 1]));
    assert!(matches!(&row[3].value, Value::Json(json) if json.contains("\"ok\"")));
    assert!(matches!(row[4].value, Value::DateTime(_)));
    assert!(matches!(&row[5].value, Value::Unsupported { text, .. } if text == "-49:00:02.123456"));

    let page = session
        .table_data()
        .unwrap()
        .browse(&table, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert_eq!(page.rows[0][7].value, row[4].value);
    assert_eq!(page.rows[0][8].value, row[5].value);
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_transactions_and_scripts() {
    let session = session().await;
    let observer = MariaDbDriver::mysql()
        .connect(&fixture().0, Some(&fixture().1))
        .await
        .unwrap();
    execute(&*session, "DROP TABLE IF EXISTS tx_native").await;
    execute(
        &*session,
        "CREATE TABLE tx_native (id INT PRIMARY KEY) ENGINE=InnoDB",
    )
    .await;
    execute(&*session, "SET SESSION completion_type = 'CHAIN'").await;
    let id = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        session.session_context().await.unwrap().transaction_open,
        Some(true)
    );
    let bind = ParameterizedExecuteRequest {
        query_id: QueryId::new(),
        sql: "INSERT INTO tx_native VALUES (?)".into(),
        params: vec![Value::Int(7)],
        max_rows: None,
        timeout: None,
    };
    assert_eq!(
        session
            .execute_parameterized(bind)
            .await
            .unwrap()
            .statements[0]
            .rows_affected,
        Some(1)
    );
    assert_eq!(rows(&*observer, "SELECT id FROM tx_native").await.len(), 0);
    for sql in [
        "/*!80000 COMMIT */",
        "CHECK TABLE tx_native",
        "SELECT 1; /* administration */ CHECK TABLE tx_native",
        "SELECT 1; ALTER TABLE tx_native ADD COLUMN v INT",
    ] {
        assert_eq!(
            session.execute(request(sql)).await.unwrap_err().code(),
            error::IMPLICIT_COMMIT_REJECTED
        );
    }
    assert_eq!(
        session.use_catalog(OTHER_DB).await.unwrap_err().code(),
        error::CATALOG_SWITCH_IN_TRANSACTION
    );
    assert_eq!(rows(&*observer, "SELECT id FROM tx_native").await.len(), 0);
    session.rollback_transaction(&id).await.unwrap();
    assert_eq!(
        session.session_context().await.unwrap().transaction_open,
        Some(false)
    );
    assert_eq!(rows(&*observer, "SELECT id FROM tx_native").await.len(), 0);

    execute(&*session, "START TRANSACTION").await;
    assert!(
        session
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Unspecified,
                read_only: false,
            })
            .await
            .is_err()
    );
    execute(&*session, "ROLLBACK AND NO CHAIN").await;
    execute(
        &*session,
        "SET sql_mode = 'ANSI_QUOTES,NO_BACKSLASH_ESCAPES,STRICT_TRANS_TABLES'",
    )
    .await;
    let script_request = request(r#"SELECT '\' AS "with;semi"; SELECT 2 AS "second""#);
    let script_id = script_request.query_id;
    let script = session.execute(script_request).await.unwrap();
    assert_eq!(script.statements.len(), 2);
    assert_eq!(
        script.first_batch.as_ref().unwrap().rows[0][0].value,
        Value::Text("\\".into())
    );
    let second = session.fetch(&script_id, 1, None, 32).await.unwrap();
    assert_eq!(second.rows[0][0].value, Value::Int(2));
    session.close().await.unwrap();
    observer.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_cancellation_and_reconnect() {
    let observer = session().await;
    let observer_query = request("SELECT SLEEP(20)");
    let query_id = observer_query.query_id;
    let (result, cancel) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(observer.execute(observer_query), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            observer.cancel(&query_id).await
        })
    })
    .await
    .expect("KILL QUERY must interrupt the actual MySQL query");
    cancel.unwrap();
    match result {
        Ok(start) => assert_eq!(start.first_batch.unwrap().rows[0][0].value, Value::Int(1)),
        Err(error) => assert_eq!(error.code(), sqarvo_common::ErrorCode::QUERY_CANCELLED),
    }
    assert_eq!(
        rows(&*observer, "SELECT 11").await[0][0].value,
        Value::Int(11)
    );
    let disconnected = session().await;
    let connection_id = &rows(&*disconnected, "SELECT CONNECTION_ID()").await[0][0].value;
    let Value::UInt(connection_id) = connection_id else {
        panic!("expected an unsigned connection id");
    };
    execute(&*observer, &format!("KILL CONNECTION {connection_id}")).await;
    assert!(disconnected.execute(request("SELECT 1")).await.is_err());
    observer.close().await.unwrap();

    let reconnected = session().await;
    execute(
        &*reconnected,
        "CREATE TEMPORARY TABLE smoke_native (id INT)",
    )
    .await;
    execute(
        &*reconnected,
        "INSERT INTO smoke_native VALUES (1), (2), (3)",
    )
    .await;
    let result =
        sqarvo_driver_testkit::smoke(&*reconnected, "SELECT id FROM smoke_native ORDER BY id", 2)
            .await
            .unwrap();
    assert_eq!((result.rows, result.batches), (3, 2));
    reconnected.close().await.unwrap();
}

fn change(column: &str, value: Value) -> ColumnChange {
    ColumnChange {
        column: column.into(),
        value,
    }
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
#[allow(clippy::too_many_lines)] // Reuse one composite key fixture for write and identity checks.
async fn mysql_table_data_and_proven_edits() {
    let session = session().await;
    for catalog in [DB, OTHER_DB] {
        execute(
            &*session,
            &format!("DROP TABLE IF EXISTS {catalog}.edit_native"),
        )
        .await;
        execute(
            &*session,
            &format!(
                "CREATE TABLE {catalog}.edit_native (
            id BIGINT UNSIGNED AUTO_INCREMENT, tenant INT, label VARCHAR(30) DEFAULT '',
            payload JSON, flag BIT(9), PRIMARY KEY (id,tenant)
        ) ENGINE=InnoDB"
            ),
        )
        .await;
    }
    execute(
        &*session,
        "INSERT INTO sqarvo_d02_other.edit_native VALUES (1,1,'other',NULL,b'1')",
    )
    .await;
    let table = object(&*session, DB, "edit_native");
    let table_data = session.table_data().unwrap();
    let first = table_data
        .insert_rows(InsertRowsRequest::new(
            table.clone(),
            vec![
                InsertRow::new(vec![
                    change("tenant", Value::Int(1)),
                    change("label", Value::Text("a".into())),
                    change("payload", Value::Json(r#"{"i":1}"#.into())),
                    change("flag", Value::Bytes(vec![1, 1])),
                ]),
                InsertRow::new(vec![
                    change("tenant", Value::Int(2)),
                    change("label", Value::Text("b".into())),
                ]),
            ],
        ))
        .await
        .unwrap();
    assert!(
        matches!(
            &first.results[0].outcome,
            InsertOutcome::Inserted { rows_affected: 1 }
        ),
        "{first:?}"
    );
    assert_eq!(
        first.results[0].key,
        Some(RowKey::new(vec![Value::UInt(1), Value::Int(1)]))
    );
    assert_eq!(
        first.results[1].key,
        Some(RowKey::new(vec![Value::UInt(2), Value::Int(2)]))
    );

    let mut options = BrowseOptions {
        sort: vec![SortKey {
            column: "label".into(),
            direction: SortDirection::Desc,
        }],
        filter: Some(Filter::new(vec![FilterCondition {
            column: "tenant".into(),
            operator: FilterOperator::Ge,
            value: Some(Value::Int(1)),
        }])),
        include_total: true,
        ..BrowseOptions::default()
    };
    let page = PageRequest {
        page_size: 1,
        page_token: None,
    };
    let first = table_data.browse(&table, &page, &options).await.unwrap();
    assert_eq!(first.total_rows, Some(2));
    assert_eq!(first.rows[0][2].value, Value::Text("b".into()));
    assert!(!first.read_only);
    assert!(first.has_more);
    assert!(first.next_page_token.is_none());
    options.offset = Some(1);
    let next = table_data.browse(&table, &page, &options).await.unwrap();
    assert_eq!(next.rows[0][2].value, Value::Text("a".into()));
    assert_eq!(next.rows[0][4].value, Value::Bytes(vec![1, 1]));
    let export = session
        .begin_table_snapshot(&table, &options)
        .await
        .unwrap();
    assert_eq!(
        table_data
            .browse(&table, &page, &options)
            .await
            .unwrap()
            .rows
            .len(),
        1
    );
    session.rollback_transaction(&export).await.unwrap();

    let query = execute(
        &*session,
        "SELECT id, tenant, label FROM edit_native WHERE id=1",
    )
    .await;
    let proof = query
        .edit_target
        .expect("native MySQL base table generation and origins");
    assert_eq!(proof.object, table);
    assert!(
        execute(&*session, "SELECT id, label FROM edit_native")
            .await
            .edit_target
            .is_none()
    );
    let update = |label: &str| RowChangeRequest {
        object: table.clone(),
        changes: vec![RowChange::Update {
            key: RowKey::new(vec![Value::UInt(1), Value::Int(1)]),
            changes: vec![change("label", Value::Text(label.into()))],
            expected_rows_affected: 1,
        }],
        query_guard: Some(QueryWriteGuard {
            target: proof.clone(),
            originals: vec![vec![
                change("id", Value::UInt(1)),
                change("tenant", Value::Int(1)),
                change("label", Value::Text("a".into())),
            ]],
        }),
    };
    table_data
        .apply_row_changes(update("edited"), &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(
        rows(&*session, "SELECT label FROM edit_native WHERE id=1").await[0][0].value,
        Value::Text("edited".into())
    );
    assert_eq!(
        rows(
            &*session,
            "SELECT label FROM sqarvo_d02_other.edit_native WHERE id=1"
        )
        .await[0][0]
            .value,
        Value::Text("other".into())
    );
    execute(
        &*session,
        "CREATE TEMPORARY TABLE edit_native (
        id BIGINT UNSIGNED, tenant INT, label VARCHAR(30), PRIMARY KEY (id,tenant)
    ) ENGINE=MyISAM",
    )
    .await;
    execute(&*session, "INSERT INTO edit_native VALUES (1,1,'a')").await;
    assert!(
        table_data
            .apply_row_changes(update("must reject shadow"), &RowChangeCancel::new())
            .await
            .is_err()
    );
    assert_eq!(
        rows(&*session, "SELECT label FROM edit_native").await[0][0].value,
        Value::Text("a".into())
    );
    execute(&*session, "DROP TEMPORARY TABLE edit_native").await;
    execute(&*session, "TRUNCATE TABLE edit_native").await;
    execute(
        &*session,
        "INSERT INTO edit_native (id,tenant,label) VALUES (1,1,'a')",
    )
    .await;
    assert!(
        table_data
            .apply_row_changes(
                update("must reject new generation"),
                &RowChangeCancel::new()
            )
            .await
            .is_err()
    );
    session.close().await.unwrap();
}

fn target(kind: SchemaKind, name: &str) -> SchemaTarget {
    SchemaTarget {
        catalog: DB.into(),
        schema: None,
        kind,
        name: name.into(),
    }
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_query_edit_proof_matches_the_resolved_write_target() {
    use sqarvo_common::ErrorCode;

    let session = session().await;
    for catalog in [DB, OTHER_DB] {
        execute(
            &*session,
            &format!("DROP TABLE IF EXISTS {catalog}.proof_scope"),
        )
        .await;
        execute(&*session, &format!(
            "CREATE TABLE {catalog}.proof_scope (id INT PRIMARY KEY, label VARCHAR(24)) ENGINE=InnoDB"
        )).await;
        execute(
            &*session,
            &format!("INSERT INTO {catalog}.proof_scope VALUES (1,'same original')"),
        )
        .await;
    }
    let proof = execute(&*session, "SELECT id, label FROM sqarvo_d02.proof_scope")
        .await
        .edit_target
        .expect("proof for the source catalog");
    let proof = QueryWriteGuard {
        target: proof,
        originals: vec![vec![
            change("id", Value::Int(1)),
            change("label", Value::Text("same original".into())),
        ]],
    };
    let provider = session.table_data().unwrap();
    let assert_wrong_target = async |object: ObjectRef| {
        let update = RowChangeRequest {
            object: object.clone(),
            changes: vec![RowChange::Update {
                key: RowKey::new(vec![Value::Int(1)]),
                changes: vec![change("label", Value::Text("wrong catalog".into()))],
                expected_rows_affected: 1,
            }],
            query_guard: Some(proof.clone()),
        };
        let failure = provider
            .apply_row_changes(update, &RowChangeCancel::new())
            .await
            .unwrap_err();
        assert_eq!(failure.code(), ErrorCode::TABLE_DATA_READ_ONLY);

        let insert = InsertRowsRequest {
            object,
            rows: vec![InsertRow::new(vec![
                change("id", Value::Int(2)),
                change("label", Value::Text("wrong catalog".into())),
            ])],
            query_guard: Some(proof.clone()),
        };
        let failure = provider.insert_rows(insert).await.unwrap_err();
        assert_eq!(failure.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    };
    let b = object(&*session, OTHER_DB, "proof_scope");
    assert_wrong_target(b.clone()).await;
    session.use_catalog(OTHER_DB).await.unwrap();
    let mut implicit_b = b;
    implicit_b.qualified_name.catalog = None;
    assert_wrong_target(implicit_b).await;

    let before = rows(
        &*session,
        "SELECT id, label FROM sqarvo_d02_other.proof_scope",
    )
    .await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0][0].value, Value::Int(1));
    assert_eq!(before[0][1].value, Value::Text("same original".into()));
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_same_value_update_and_missing_match_return_distinct_receipts() {
    use sqarvo_driver_api::ChangeOutcome;

    let session = session().await;
    execute(&*session, "DROP TABLE IF EXISTS matched_rows").await;
    execute(
        &*session,
        "CREATE TABLE matched_rows (id INT PRIMARY KEY, label VARCHAR(24)) ENGINE=InnoDB",
    )
    .await;
    execute(&*session, "INSERT INTO matched_rows VALUES (1,'same')").await;
    let table = object(&*session, DB, "matched_rows");
    let report = session
        .table_data()
        .unwrap()
        .apply_row_changes(
            RowChangeRequest {
                object: table,
                changes: [1, 2]
                    .into_iter()
                    .map(|id| RowChange::Update {
                        key: RowKey::new(vec![Value::Int(id)]),
                        changes: vec![change("label", Value::Text("same".into()))],
                        expected_rows_affected: 1,
                    })
                    .collect(),
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        report.results[0].outcome,
        ChangeOutcome::Applied { rows_affected: 1 }
    );
    assert_eq!(report.results[0].rows_affected(), 1);
    assert_eq!(report.results[1].outcome, ChangeOutcome::RowNotFound);
    assert_eq!(report.results[1].rows_affected(), 0);
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_warning_probe_preserves_native_diagnostics_before_a_read() {
    let session = session().await;
    rows(
        &*session,
        "SELECT CAST('sqarvo warning fixture' AS UNSIGNED)",
    )
    .await;
    let warning_count = rows(&*session, " show count(*) warnings ; ").await;
    assert!(matches!(
        warning_count[0][0].value,
        Value::Int(1) | Value::UInt(1)
    ));
    let warnings = rows(&*session, "SHOW WARNINGS LIMIT 0, 1;").await;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0][0].value, Value::Text("Warning".into()));

    assert!(
        session
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: "SELECT d02_absent_column".to_owned(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .is_err()
    );
    let errors = rows(&*session, "SHOW ERRORS;").await;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0][0].value, Value::Text("Error".into()));

    let read = rows(&*session, "SELECT 42 AS result").await;
    assert_eq!(read[0][0].value, Value::Int(42));
    let warning_count = rows(&*session, "SHOW COUNT(*) WARNINGS").await;
    assert!(matches!(
        warning_count[0][0].value,
        Value::Int(0) | Value::UInt(0)
    ));
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_managed_decimal_precision_and_zero_receipts() {
    use sqarvo_common::ErrorCode;

    let session = session().await;
    execute(&*session, "DROP TABLE IF EXISTS managed_numeric").await;
    execute(
        &*session,
        "CREATE TABLE managed_numeric (
        id BIGINT UNSIGNED AUTO_INCREMENT,
        tenant INT NOT NULL,
        amount DECIMAL(6,2) NOT NULL,
        PRIMARY KEY (id, tenant)
    ) ENGINE=InnoDB",
    )
    .await;
    let table = object(&*session, DB, "managed_numeric");
    let provider = session.table_data().unwrap();
    let insert_row = |id, amount: Decimal| {
        InsertRow::new(vec![
            change("id", Value::UInt(id)),
            change("tenant", Value::Int(7)),
            change("amount", Value::Decimal(amount)),
        ])
    };
    let exact = Decimal::new("1250", 2).unwrap();
    let rounded = Decimal::new("12555", 3).unwrap();
    let insert = |rows| InsertRowsRequest::new(table.clone(), rows);
    let initial = provider
        .insert_rows(insert(vec![insert_row(0, exact.clone())]))
        .await
        .unwrap();
    assert_eq!(
        initial.results[0].key,
        Some(RowKey::new(vec![Value::UInt(1), Value::Int(7)]))
    );
    execute(
        &*session,
        "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_AUTO_VALUE_ON_ZERO')",
    )
    .await;
    let zero = provider
        .insert_rows(insert(vec![insert_row(0, exact.clone())]))
        .await
        .unwrap();
    assert_eq!(
        zero.results[0].key,
        Some(RowKey::new(vec![Value::UInt(0), Value::Int(7)]))
    );

    let mixed = provider
        .insert_rows(insert(vec![
            insert_row(10, exact.clone()),
            insert_row(11, rounded.clone()),
        ]))
        .await
        .unwrap();
    assert!(mixed.rolled_back);
    assert_eq!(mixed.rows_affected(), 0);
    assert_eq!(
        mixed.results[1].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_TRUNCATED_VALUE)
    );
    let update = RowChangeRequest {
        object: table.clone(),
        changes: vec![RowChange::Update {
            key: RowKey::new(vec![Value::UInt(1), Value::Int(7)]),
            changes: vec![change("amount", Value::Decimal(rounded))],
            expected_rows_affected: 1,
        }],
        query_guard: None,
    };
    let error = provider
        .apply_row_changes(update, &RowChangeCancel::new())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_TRUNCATED_VALUE);
    let persisted = rows(
        &*session,
        "SELECT id, amount FROM managed_numeric ORDER BY id",
    )
    .await;
    assert_eq!(persisted.len(), 2);
    assert_eq!(persisted[0][0].value, Value::UInt(0));
    assert_eq!(persisted[1][0].value, Value::UInt(1));
    assert_eq!(persisted[1][1].value, Value::Decimal(exact.clone()));

    execute(&*session, "SET SESSION sql_notes = 0").await;
    let failure = provider
        .insert_rows(insert(vec![insert_row(20, exact)]))
        .await
        .unwrap_err();
    assert_eq!(failure.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable MySQL table-scoped and role-scoped fixture users"]
async fn mysql_limited_grants_preserve_browse_and_restrict_edit_proof() {
    let (mut params, secret) = fixture();
    params.username = Some("d02_limited".into());
    let driver = MariaDbDriver::mysql();
    let limited = driver.connect(&params, Some(&secret)).await.unwrap();
    let table = object(&*limited, DB, "least_native");
    let query = execute(&*limited, "SELECT id, label FROM least_native ORDER BY id").await;
    assert!(
        query.edit_target.is_none(),
        "PROCESS is required for table-generation proof"
    );
    assert!(
        limited
            .execute(request(
                "SELECT TABLE_ID FROM information_schema.INNODB_TABLES LIMIT 1"
            ))
            .await
            .is_err()
    );
    assert!(
        limited
            .execute(request("SELECT id FROM sqarvo_d02_other.least_native"))
            .await
            .is_err()
    );
    let provider = limited.table_data().unwrap();
    let page = provider
        .browse(&table, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert!(!page.read_only);
    let inserted = provider
        .insert_rows(InsertRowsRequest::new(
            table,
            vec![InsertRow::new(vec![
                change("id", Value::Int(2)),
                change("label", Value::Text("table grant".into())),
            ])],
        ))
        .await
        .unwrap();
    assert!(inserted.results[0].outcome.is_inserted(), "{inserted:?}");
    let definition = limited
        .schema_snapshot(target(SchemaKind::Table, "least_native"))
        .await
        .unwrap();
    assert_eq!(
        definition.actions["add_column"],
        Availability::PermissionDenied
    );
    assert_eq!(
        definition.coverage["field_editing"],
        Availability::PermissionDenied
    );
    limited.close().await.unwrap();

    params.username = Some("d02_role_reader".into());
    let reader = driver.connect(&params, Some(&secret)).await.unwrap();
    let role = rows(&*reader, "SELECT CURRENT_ROLE()").await;
    assert!(matches!(&role[0][0].value, Value::Text(text) if text.contains("d02_read_role")));
    let query = execute(&*reader, "SELECT id, label FROM least_native ORDER BY id").await;
    assert_eq!(query.first_batch.unwrap().rows.len(), 2);
    assert!(query.edit_target.is_none());
    let table = object(&*reader, DB, "least_native");
    assert!(
        reader
            .table_data()
            .unwrap()
            .insert_rows(InsertRowsRequest::new(
                table,
                vec![InsertRow::new(vec![change("id", Value::Int(3))]),]
            ))
            .await
            .is_err()
    );
    let definition = reader
        .schema_snapshot(target(SchemaKind::Table, "least_native"))
        .await
        .unwrap();
    assert_ne!(
        definition.coverage["field_editing"],
        Availability::Available
    );
    reader.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
async fn mysql_native_whole_table_actions() {
    let writer = session().await;
    let browser = session().await;
    execute(&*writer, "DROP TABLE IF EXISTS action_native").await;
    execute(
        &*writer,
        "CREATE TABLE action_native (id INT PRIMARY KEY AUTO_INCREMENT)",
    )
    .await;
    let target = object(&*browser, DB, "action_native");
    let provider = browser.table_data().unwrap();
    execute(&*writer, "INSERT INTO action_native () VALUES ()").await;
    provider
        .execute_table_action(target.clone(), TableAction::Empty)
        .await
        .unwrap();
    assert_eq!(
        rows(&*writer, "SELECT id FROM action_native").await.len(),
        0
    );
    execute(&*writer, "INSERT INTO action_native () VALUES ()").await;
    assert_eq!(
        rows(&*writer, "SELECT id FROM action_native").await[0][0].value,
        Value::Int(2)
    );
    provider
        .execute_table_action(target, TableAction::Truncate)
        .await
        .unwrap();
    execute(&*writer, "INSERT INTO action_native () VALUES ()").await;
    assert_eq!(
        rows(&*writer, "SELECT id FROM action_native").await[0][0].value,
        Value::Int(1)
    );
    writer.close().await.unwrap();
    browser.close().await.unwrap();
}

async fn apply(
    session: &dyn DriverSession,
    target: SchemaTarget,
    action: Action,
    protection: ConcurrencyProtection,
) {
    let plan = sqarvo_driver_testkit::schema_policy_is_enforced(
        session,
        target,
        action,
        ExecutionPolicy {
            atomicity: Atomicity::ImplicitCommit,
            protection,
        },
    )
    .await
    .unwrap();
    let marker = session.schema_recovery_marker().await.unwrap();
    let receipt = session.schema_apply(vec![plan], marker).await.unwrap();
    assert_eq!(receipt.outcome, Outcome::Succeeded, "{receipt:?}");
    assert_eq!(receipt.steps[0].state, StepState::Confirmed);
}

#[tokio::test]
#[ignore = "requires a disposable MySQL fixture"]
#[allow(clippy::too_many_lines)] // Check table changes and the dependent view on one fixture.
async fn mysql_structured_create_index_and_view() {
    let session = session().await;
    execute(&*session, "DROP VIEW IF EXISTS design_view").await;
    execute(&*session, "DROP TABLE IF EXISTS design_table").await;
    let table = target(SchemaKind::Table, "design_table");
    let view = target(SchemaKind::View, "design_view");
    apply(
        &*session,
        table.clone(),
        Action::CreateTable {
            columns: vec![
                Column {
                    name: "id".into(),
                    kind: DdlType::Integer,
                    nullable: false,
                    default: None,
                    identity: false,
                },
                Column {
                    name: "label".into(),
                    kind: DdlType::Varchar(30),
                    nullable: true,
                    default: None,
                    identity: false,
                },
            ],
            primary_key: vec!["id".into()],
            unique_constraints: Vec::new(),
            if_not_exists: false,
        },
        ConcurrencyProtection::NativeConflict,
    )
    .await;
    apply(
        &*session,
        table.clone(),
        Action::CreateIndex {
            index: "by_label".into(),
            columns: vec!["label".into()],
            unique: false,
        },
        ConcurrencyProtection::NativeLock,
    )
    .await;
    apply(
        &*session,
        table.clone(),
        Action::AddColumn {
            column: Column {
                name: "optional_note".into(),
                kind: DdlType::Varchar(24),
                nullable: true,
                default: None,
                identity: false,
            },
        },
        ConcurrencyProtection::NativeLock,
    )
    .await;
    let definition = session.schema_snapshot(table).await.unwrap();
    assert_eq!(definition.actions["drop_table"], Availability::Unsupported);
    assert_eq!(
        definition.actions["rename_column"],
        Availability::Unsupported
    );
    assert_eq!(definition.actions["drop_column"], Availability::Unsupported);
    assert_eq!(definition.actions["add_column"], Availability::Available);
    assert_eq!(
        definition.coverage["field_editing"],
        Availability::Available
    );
    assert!(
        definition
            .columns
            .iter()
            .any(|column| column.name == "optional_note")
    );
    assert!(
        definition
            .columns
            .iter()
            .all(|column| column.properties["design_locked"] == "true")
    );
    assert!(
        definition
            .indexes
            .iter()
            .any(|index| index.name == "by_label")
    );
    execute(
        &*session,
        "INSERT INTO design_table (id,label) VALUES (1, 'one'), (2, 'two')",
    )
    .await;
    apply(
        &*session,
        view.clone(),
        Action::CreateView {
            query: "SELECT id FROM sqarvo_d02.design_table WHERE id=1".into(),
        },
        ConcurrencyProtection::NativeConflict,
    )
    .await;
    apply(
        &*session,
        view.clone(),
        Action::AlterView {
            query: "SELECT id FROM sqarvo_d02.design_table WHERE id=2".into(),
        },
        ConcurrencyProtection::Optimistic,
    )
    .await;
    let definition = session.schema_snapshot(view).await.unwrap();
    assert_eq!(definition.options["algorithm"], "UNDEFINED");
    assert_eq!(
        rows(&*session, "SELECT id FROM design_view").await[0][0].value,
        Value::Int(2)
    );
    session.close().await.unwrap();
}
