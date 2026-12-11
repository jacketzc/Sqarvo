//! Use only an explicitly provisioned, disposable loopback PostgreSQL cluster.

use std::collections::BTreeMap;
use std::time::Duration;

use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_driver_api::{
    ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest, IsolationLevel, NameMatch,
    ObjectFilter, ObjectKind, ObjectRef, PageRequest, ParameterizedExecuteRequest, QualifiedName,
    Secret, TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_postgresql::PostgresqlDriver;
use sqarvo_driver_testkit::{TransactionProbe, batch_drain_has_no_loss};
use tokio::time::{sleep, timeout};

fn configuration(database: &str) -> (ConnectionParams, Secret) {
    let port = std::env::var("D03_PG_TEST_PORT")
        .expect("set D03_PG_TEST_PORT to the disposable server port")
        .parse::<u16>()
        .expect("valid test port");
    assert_ne!(
        port, 5432,
        "use a distinct temporary PostgreSQL server port"
    );
    let cert_file =
        std::env::var("D03_PG_TEST_CA").expect("set D03_PG_TEST_CA to the synthetic CA path");
    let pem = std::fs::read_to_string(cert_file).expect("read synthetic CA");
    let password = std::env::var("D03_PG_TEST_PASSWORD").expect("set the disposable test password");
    (
        ConnectionParams {
            driver_id: DriverId::new("postgresql").unwrap(),
            host: "127.0.0.1".to_owned(),
            port,
            database: Some(database.to_owned()),
            username: Some("d03_test".to_owned()),
            credential_ref: None,
            tls: TlsMode::VerifyFull,
            tls_server_name: Some("localhost".to_owned()),
            properties: BTreeMap::from([("tls_ca_pem".to_owned(), pem)]),
        },
        Secret::new(password),
    )
}

async fn connect(database: &str) -> Box<dyn DriverSession> {
    let (params, secret) = configuration(database);
    PostgresqlDriver::new()
        .connect(&params, Some(&secret))
        .await
        .unwrap()
}

fn request(sql: &str) -> ExecuteRequest {
    ExecuteRequest {
        query_id: QueryId::new(),
        sql: sql.to_owned(),
        max_rows: None,
        timeout: Some(Duration::from_secs(10)),
    }
}

async fn sql(session: &dyn DriverSession, statement: &str) -> Vec<sqarvo_driver_api::Row> {
    let start = session.execute(request(statement)).await.unwrap();
    start.first_batch.map_or_else(Vec::new, |batch| {
        assert!(!batch.has_more);
        batch.rows
    })
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster with TLS and SCRAM"]
async fn tls_authentication_and_no_plaintext_fallback() {
    let driver = PostgresqlDriver::new();
    let (mut params, secret) = configuration("postgres");
    let report = driver
        .test_connection(&params, Some(&secret))
        .await
        .unwrap();
    println!("server_version={}", report.server_version.unwrap());
    let session = driver.connect(&params, Some(&secret)).await.unwrap();
    let rows = sql(
        &*session,
        "SELECT ssl FROM pg_catalog.pg_stat_ssl WHERE pid = pg_catalog.pg_backend_pid()",
    )
    .await;
    assert_eq!(rows[0][0].value, Value::Bool(true));
    params.tls_server_name = Some("different.invalid".to_owned());
    assert!(
        driver
            .test_connection(&params, Some(&secret))
            .await
            .is_err()
    );
    params.tls_server_name = Some("localhost".to_owned());
    params.properties.clear();
    assert!(
        driver
            .test_connection(&params, Some(&secret))
            .await
            .is_err()
    );
    let (params, _) = configuration("postgres");
    let wrong = Secret::new("synthetic-incorrect-password".to_owned());
    let error = driver
        .test_connection(&params, Some(&wrong))
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        ErrorCode::from_static("postgresql.authentication")
    );
    assert!(!format!("{error:?}").contains("synthetic-incorrect-password"));
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn precision_streaming_and_native_returning() {
    let session = connect("postgres").await;
    let rows = sql(&*session, "SELECT -123456789012345678901234567890.0001234500::numeric, '0.00000000001'::numeric, '1.2300'::numeric, 'NaN'::numeric, '550e8400-e29b-41d4-a716-446655440000'::uuid, '{\"large\":123456789012345678901234567890}'::jsonb, ARRAY[1,NULL,3], '[0:1]={1,2}'::int[], decode('00ff','hex'), '2026-10-31T16:31:23.123456+09:00'::timestamptz, ''::text, NULL::text").await;
    let row = &rows[0];
    for (idx, expected) in [
        (0, "-123456789012345678901234567890.0001234500"),
        (1, "0.00000000001"),
        (2, "1.2300"),
    ] {
        let Value::Decimal(value) = &row[idx].value else {
            panic!("expected exact numeric")
        };
        assert_eq!(value.to_string(), expected);
    }
    assert!(matches!(&row[3].value, Value::Unsupported { text, .. } if text == "NaN"));
    assert!(matches!(row[4].value, Value::Uuid(_)));
    assert!(
        matches!(&row[5].value, Value::Json(value) if value.contains("123456789012345678901234567890"))
    );
    assert_eq!(
        row[6].value,
        Value::Array(vec![Value::Int(1), Value::Null, Value::Int(3)])
    );
    assert!(matches!(row[7].value, Value::Unsupported { .. }));
    assert_eq!(row[8].value, Value::Bytes(vec![0, 255]));
    assert!(
        matches!(row[9].value, Value::Timestamp(value) if value.hour() == 7 && value.microsecond() == 123_456)
    );
    assert_eq!(row[10].value, Value::Text(String::new()));
    assert_eq!(row[11].value, Value::Null);
    let value = row[0].value.clone();
    sql(
        &*session,
        "CREATE TEMP TABLE d03_precision (id bigint GENERATED ALWAYS AS IDENTITY, amount numeric)",
    )
    .await;
    let write = session
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id: QueryId::new(),
            sql: "INSERT INTO d03_precision(amount) VALUES ($1) RETURNING id, amount".to_owned(),
            params: vec![value.clone()],
            max_rows: None,
            timeout: Some(Duration::from_secs(5)),
        })
        .await
        .unwrap();
    assert_eq!(write.statements[0].rows_affected, Some(1));
    let row = &write.first_batch.unwrap().rows[0];
    assert_eq!(row[0].value, Value::Int(1));
    assert_eq!(row[1].value, value);
    batch_drain_has_no_loss(&*session, "SELECT i FROM generate_series(1, 101) AS i", 11)
        .await
        .unwrap();
    sqarvo_driver_testkit::oversized_cell_is_truncated(&*session, "SELECT repeat('€', 100000)")
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn cancellation_transaction_and_session_isolation() {
    let session = connect("postgres").await;
    let other = connect("d03_other").await;
    let probe = TransactionProbe {
        create_table: "CREATE TEMP TABLE d03_txn (v int PRIMARY KEY)",
        insert_row: "INSERT INTO d03_txn VALUES (1)",
        count_rows: "SELECT count(*) FROM d03_txn",
        drop_table: "DROP TABLE IF EXISTS pg_temp.d03_txn",
    };
    sqarvo_driver_testkit::transaction_commit_and_rollback_are_atomic(&*session, &probe)
        .await
        .unwrap();
    sqarvo_driver_testkit::close_is_idempotent_and_use_after_close_is_rejected(&*other)
        .await
        .unwrap();
    let other = connect("d03_other").await;
    let transaction = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Serializable,
            read_only: false,
        })
        .await
        .unwrap();
    sql(&*session, "CREATE TEMP TABLE d03_cancel_txn (v int)").await;
    let request = request("SELECT pg_catalog.pg_sleep(20)");
    let id = request.query_id;
    let (result, ()) = tokio::join!(session.execute(request), async {
        sleep(Duration::from_millis(400)).await;
        timeout(Duration::from_secs(4), session.cancel(&id))
            .await
            .unwrap()
            .unwrap();
        session.cancel(&id).await.unwrap();
    },);
    assert_eq!(result.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    assert_eq!(
        session
            .commit_transaction(&transaction)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::from_static("postgresql.transaction_aborted")
    );
    session.rollback_transaction(&transaction).await.unwrap();
    session.rollback_transaction(&transaction).await.unwrap();
    let rows = sql(
        &*session,
        "SELECT to_regclass('pg_temp.d03_cancel_txn') IS NULL",
    )
    .await;
    assert_eq!(rows[0][0].value, Value::Bool(true));
    assert_eq!(
        other
            .session_context()
            .await
            .unwrap()
            .default_catalog
            .as_deref(),
        Some("d03_other")
    );
    assert_eq!(sql(&*other, "SELECT 42").await[0][0].value, Value::Int(42));
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
#[allow(clippy::too_many_lines)] // One disposable schema fixture serves all catalog assertions.
async fn catalogs_schema_identity_filter_and_definition() {
    let session = connect("postgres").await;
    for ddl in [
        "CREATE SCHEMA d03_l",
        "CREATE SCHEMA d03_r",
        "CREATE TABLE d03_l.\"same_%\" (a int, b numeric(19, -2), PRIMARY KEY (b,a))",
        "CREATE TABLE d03_r.\"same_%\" (different text)",
        "ALTER TABLE d03_l.\"same_%\" ADD CONSTRAINT d03_check CHECK (a > 0)",
        "CREATE TABLE d03_l.same_other (c int)",
        "ALTER TABLE d03_l.same_other ADD COLUMN parent_amount numeric(19, -2)",
        "ALTER TABLE d03_l.same_other ADD CONSTRAINT d03_fk FOREIGN KEY (parent_amount, c) REFERENCES d03_l.\"same_%\"(b, a) ON DELETE CASCADE",
        "CREATE VIEW d03_l.v AS SELECT a FROM d03_l.\"same_%\"",
        "CREATE MATERIALIZED VIEW d03_l.mv AS SELECT a FROM d03_l.\"same_%\"",
        "CREATE SEQUENCE d03_l.s",
        "CREATE TYPE d03_l.test_enum AS ENUM ('a')",
        "CREATE FUNCTION d03_l.f() RETURNS int LANGUAGE sql AS $$SELECT 42$$",
        "CREATE FUNCTION d03_l.tf() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RETURN NEW; END;$$",
        "CREATE TRIGGER touch BEFORE INSERT ON d03_l.\"same_%\" FOR EACH ROW EXECUTE FUNCTION d03_l.tf()",
        "CREATE PROCEDURE d03_l.p() LANGUAGE sql AS $$SELECT 42$$",
    ] {
        let result = session.execute(request(ddl)).await;
        assert!(result.is_ok(), "fixture DDL {ddl}: {result:?}");
    }
    let metadata = session.metadata().unwrap();
    let root = metadata
        .list_children(None, &PageRequest::default())
        .await
        .unwrap();
    assert!(
        root.items
            .iter()
            .any(|node| node.display_name == "d03_other")
    );
    let catalog = ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(None, None, "postgres"),
        kind: ObjectKind::Catalog,
    };
    let schemas = metadata
        .list_children(Some(catalog), &PageRequest::default())
        .await
        .unwrap();
    assert!(
        schemas
            .items
            .iter()
            .any(|node| node.display_name == "d03_l")
    );
    let schema = ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(Some("postgres".to_owned()), None, "d03_l"),
        kind: ObjectKind::Schema,
    };
    let children = metadata
        .list_children(Some(schema.clone()), &PageRequest::default())
        .await
        .unwrap();
    for kind in [
        ObjectKind::Table,
        ObjectKind::View,
        ObjectKind::MaterializedView,
        ObjectKind::Index,
        ObjectKind::Sequence,
        ObjectKind::Function,
        ObjectKind::Procedure,
        ObjectKind::Trigger,
        ObjectKind::Type,
    ] {
        assert!(
            children.items.iter().any(|node| node.kind == kind),
            "missing {kind:?}"
        );
    }
    let filter = ObjectFilter {
        name: Some(NameMatch::Contains("_%".to_owned())),
        kinds: vec![ObjectKind::Table],
    };
    let page = metadata
        .list_children_filtered(Some(schema), &filter, &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let object = ObjectRef {
        session_id: session.session_id(),
        qualified_name: page.items[0].qualified_name.clone(),
        kind: ObjectKind::Table,
    };
    let pk = metadata.primary_key(&object).await.unwrap();
    assert_eq!(
        pk.columns
            .iter()
            .map(|col| col.name.as_str())
            .collect::<Vec<_>>(),
        ["b", "a"]
    );
    let columns = metadata.columns(&object).await.unwrap();
    assert_eq!(
        columns[1].original_type_name.as_deref(),
        Some("numeric(19,-2)")
    );
    let ddl = metadata.ddl(&object).await.unwrap();
    assert!(ddl.is_consistent());
    assert!(!ddl.exact);
    assert!(ddl.text.contains("PRIMARY KEY (b, a)"));
    let read = sqarvo_driver_api::driver::QueryCancellation::new(QueryId::new());
    let indexes = metadata.index_details(&object, &read).await.unwrap();
    assert!(indexes[0].primary);
    assert_eq!(indexes[0].parts[0].name.as_deref(), Some("b"));
    let constraints = metadata.table_constraints(&object, &read).await.unwrap();
    assert!(
        constraints
            .constraints
            .iter()
            .any(|constraint| constraint.name.as_deref() == Some("d03_check"))
    );
    let child = ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(
            Some("postgres".to_owned()),
            Some("d03_l".to_owned()),
            "same_other",
        ),
        kind: ObjectKind::Table,
    };
    let keys = metadata.foreign_keys(&child, &read).await.unwrap();
    assert_eq!(keys[0].target, object.qualified_name);
    assert_eq!(keys[0].columns[0].local, "parent_amount");
    assert_eq!(keys[0].columns[0].referenced.as_deref(), Some("b"));
    assert_eq!(keys[0].on_delete, "CASCADE");
    let mut foreign = object;
    foreign.qualified_name.catalog = Some("d03_other".to_owned());
    assert!(metadata.columns(&foreign).await.is_err());
    sql(&*session, "DROP SCHEMA d03_l CASCADE").await;
    sql(&*session, "DROP SCHEMA d03_r CASCADE").await;
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn scripts_are_ordered_and_stop_at_the_failed_statement() {
    use sqarvo_driver_api::driver::QueryCancellation;
    use sqarvo_driver_testkit::MultiStatementFixture;

    let session = connect("postgres").await;
    sql(
        &*session,
        "CREATE TEMP TABLE d03_script (id int PRIMARY KEY)",
    )
    .await;
    sql(&*session, "INSERT INTO d03_script VALUES (1), (2), (3)").await;
    let fixture = MultiStatementFixture {
        script: "SELECT id FROM d03_script ORDER BY id; UPDATE d03_script SET id = id; SELECT length($$;$$)".to_owned(),
        statement_count: 3,
        first_result_rows: 3,
        failing_script: "INSERT INTO d03_script VALUES (4); SELECT no_such_column; INSERT INTO d03_script VALUES (5)".to_owned(),
        failed_index: 1,
        probe_sql: "SELECT count(*) FROM d03_script".to_owned(),
        probe_after_script: 3,
        probe_after_failure: 4,
    };
    sqarvo_driver_testkit::multiple_statements_execute_sequentially(&*session, &fixture)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let request = request("SELECT generate_series(1, 3000); INSERT INTO d03_script VALUES (6)");
    let cancel = QueryCancellation::new(request.query_id);
    let receipt = session
        .dispatch_script(request, cancel)
        .unwrap()
        .await
        .unwrap();
    assert!(receipt.statements.is_empty());
    assert_eq!(
        sql(&*session, "SELECT max(id) FROM d03_script").await[0][0].value,
        Value::Int(6)
    );
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
#[allow(clippy::too_many_lines)] // Browse and mutations share the same seeded composite keys.
async fn browse_filters_composite_keys_and_atomic_inserts() {
    use sqarvo_driver_api::{
        BrowseOptions, ColumnChange, Filter, FilterCondition, FilterOperator, InsertRow,
        InsertRowsRequest, RowChange, RowChangeCancel, RowChangeRequest, RowKey, RowOrder,
        SortDirection, SortKey, TotalKind,
    };

    let session = connect("postgres").await;
    sql(&*session, "CREATE TEMP TABLE d03_browse (id bigint GENERATED ALWAYS AS IDENTITY, group_id int DEFAULT 1, label text NOT NULL UNIQUE, PRIMARY KEY (group_id,id))").await;
    let rows = sql(&*session, "SELECT current_schema()::text, nspname::text FROM pg_catalog.pg_namespace WHERE oid = pg_catalog.pg_my_temp_schema()").await;
    let Value::Text(schema) = rows[0][1].value.clone() else {
        panic!("expected temp schema")
    };
    let table = ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(Some("postgres".to_owned()), Some(schema), "d03_browse"),
        kind: ObjectKind::Table,
    };
    let provider = session.table_data().unwrap();
    let insert = |label: &str| {
        InsertRow::new(vec![ColumnChange {
            column: "label".to_owned(),
            value: Value::Text(label.to_owned()),
        }])
    };
    let result = provider
        .insert_rows(InsertRowsRequest::new(
            table.clone(),
            vec![insert("b"), insert("a"), insert("c")],
        ))
        .await
        .unwrap();
    assert_eq!(result.rows_affected(), 3);
    let id = result.results[0].key.clone().unwrap();
    assert_eq!(id, RowKey::new(vec![Value::Int(1), Value::Int(1)]));
    let failed = provider
        .insert_rows(InsertRowsRequest::new(
            table.clone(),
            vec![insert("a"), insert("should_roll_back")],
        ))
        .await
        .unwrap();
    assert!(failed.rolled_back);
    assert_eq!(failed.rows_affected(), 0);
    assert!(failed.results.iter().all(|result| result.key.is_none()));
    assert_eq!(
        failed.results[0].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_UNIQUE_VIOLATION)
    );
    let page_one = provider
        .browse(
            &table,
            &PageRequest {
                page_size: 1,
                page_token: None,
            },
            &BrowseOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(page_one.ordering, RowOrder::PrimaryKeyAscending);
    assert!(page_one.has_more && !page_one.read_only);
    assert_eq!(page_one.rows[0][2].value, Value::Text("b".to_owned()));
    let page_two = provider
        .browse(
            &table,
            &PageRequest {
                page_size: 1,
                page_token: page_one.next_page_token,
            },
            &BrowseOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(page_two.rows[0][2].value, Value::Text("a".to_owned()));
    let sorted = provider
        .browse(
            &table,
            &PageRequest::default(),
            &BrowseOptions {
                sort: vec![SortKey {
                    column: "label".to_owned(),
                    direction: SortDirection::Desc,
                }],
                filter: Some(Filter::new(vec![FilterCondition {
                    column: "label".to_owned(),
                    operator: FilterOperator::Ne,
                    value: Some(Value::Text("a".to_owned())),
                }])),
                include_total: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(sorted.ordering, RowOrder::RequestedSort);
    assert_eq!(sorted.total_kind, TotalKind::Exact);
    assert_eq!(sorted.total_rows, Some(2));
    assert_eq!(sorted.rows[0][2].value, Value::Text("c".to_owned()));
    let cancel = RowChangeCancel::new();
    let changed = provider
        .apply_row_changes(
            RowChangeRequest {
                object: table.clone(),
                changes: vec![RowChange::Update {
                    key: id.clone(),
                    expected_rows_affected: 1,
                    changes: vec![ColumnChange {
                        column: "label".to_owned(),
                        value: Value::Text("new".to_owned()),
                    }],
                }],
                query_guard: None,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    let deleted = provider
        .apply_row_changes(
            RowChangeRequest {
                object: table,
                changes: vec![RowChange::Delete {
                    key: id,
                    expected_rows_affected: 1,
                }],
                query_guard: None,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    assert_eq!(
        sql(&*session, "SELECT count(*) FROM d03_browse").await[0][0].value,
        Value::Int(2)
    );
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn native_trace_logs_exclude_sql_and_server_diagnostics() {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let capture = Capture::default();
    let output = capture.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || output.clone())
        .try_init()
        .unwrap();
    tracing::info!("d03-capture-is-active");
    let session = connect("postgres").await;
    sql(
        &*session,
        "DO $$ BEGIN RAISE NOTICE 'd03-native-notice-content'; END $$",
    )
    .await;
    let error = session
        .execute(request(
            "DO $$ BEGIN RAISE EXCEPTION 'd03-native-error-content'; END $$",
        ))
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains("d03-native-error-content"));
    let output = capture.0.lock().unwrap();
    let logged = String::from_utf8_lossy(&output);
    assert!(logged.contains("d03-capture-is-active"));
    assert!(!logged.contains("d03-native-notice-content"));
    assert!(!logged.contains("d03-native-error-content"));
}
