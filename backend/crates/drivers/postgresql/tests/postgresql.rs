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

#[test]
fn definition_capabilities_match_the_supported_object_kinds() {
    let driver = PostgresqlDriver::new();
    let capabilities = &driver.descriptor().capabilities;
    assert!(capabilities.ddl_generation);
    assert!(!capabilities.metadata_functions);
    assert!(!capabilities.metadata_procedures);
    assert!(!capabilities.metadata_triggers);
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
    if let Ok(expected_locale) = std::env::var("D03_PG_TEST_LC_MESSAGES") {
        let locale = sql(&*session, "SHOW lc_messages").await;
        assert_eq!(locale[0][0].value, Value::Text(expected_locale.clone()));
        println!("lc_messages={expected_locale}");
    }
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
    provider
        .browse(&table, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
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

async fn temp_table_ref(session: &dyn DriverSession, name: &str) -> ObjectRef {
    let rows = sql(session, "SELECT nspname::text FROM pg_catalog.pg_namespace WHERE oid = pg_catalog.pg_my_temp_schema()").await;
    let Value::Text(schema) = rows[0][0].value.clone() else {
        panic!("expected temp schema")
    };
    table_ref(session, &schema, name)
}

fn table_ref(session: &dyn DriverSession, schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(
            Some("postgres".to_owned()),
            Some(schema.to_owned()),
            name,
        ),
        kind: ObjectKind::Table,
    }
}

async fn delete_key(
    session: &dyn DriverSession,
    table: ObjectRef,
    key: Value,
) -> sqarvo_common::Result<sqarvo_driver_api::RowChangeReport> {
    use sqarvo_driver_api::{RowChange, RowChangeCancel, RowChangeRequest, RowKey};
    session
        .table_data()
        .unwrap()
        .apply_row_changes(
            RowChangeRequest {
                object: table,
                changes: vec![RowChange::Delete {
                    key: RowKey::new(vec![key]),
                    expected_rows_affected: 1,
                }],
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
#[allow(clippy::too_many_lines)] // Exact and unsupported keys share the same native paging assertions.
async fn end_of_day_and_array_keys_cannot_target_another_row() {
    use sqarvo_driver_api::{BrowseOptions, ReadOnlyReason};
    let session = connect("postgres").await;
    sql(
        &*session,
        "CREATE TEMP TABLE d03_times (k time PRIMARY KEY, marker text)",
    )
    .await;
    sql(
        &*session,
        "INSERT INTO d03_times VALUES ('00:00:00', 'midnight'), ('24:00:00', 'end')",
    )
    .await;
    sql(
        &*session,
        "CREATE TEMP TABLE d03_arrays (k int[] PRIMARY KEY)",
    )
    .await;
    sql(
        &*session,
        "INSERT INTO d03_arrays VALUES (ARRAY[1]), (ARRAY[2])",
    )
    .await;
    let provider = session.table_data().unwrap();
    let rows = sql(&*session, "SELECT k FROM d03_times ORDER BY k").await;
    assert_eq!(rows[0][0].value, Value::Time(time::Time::MIDNIGHT));
    assert!(
        matches!(&rows[1][0].value, Value::Unsupported { type_name, text } if type_name == "time" && text == "24:00:00")
    );
    for (table_name, expected) in [
        ("d03_times", rows[1][0].value.clone()),
        ("d03_arrays", Value::Array(vec![Value::Int(2)])),
    ] {
        let table = temp_table_ref(&*session, table_name).await;
        let first = provider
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
        assert!(first.has_more && first.next_page_token.is_none() && first.read_only);
        assert_eq!(
            first.read_only_reason,
            Some(ReadOnlyReason::DriverUnsupported)
        );
        let second = provider
            .browse(
                &table,
                &PageRequest {
                    page_size: 1,
                    page_token: None,
                },
                &BrowseOptions {
                    offset: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(second.rows[0][0].value, expected);
        assert_eq!(
            delete_key(&*session, table.clone(), expected)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::TABLE_DATA_READ_ONLY
        );
    }
    sql(
        &*session,
        "CREATE TEMP TABLE d03_decimals (k numeric PRIMARY KEY)",
    )
    .await;
    sql(
        &*session,
        "INSERT INTO d03_decimals VALUES (1234567890123456789.12345), ('NaN')",
    )
    .await;
    let decimals = temp_table_ref(&*session, "d03_decimals").await;
    let first = provider
        .browse(
            &decimals,
            &PageRequest {
                page_size: 1,
                page_token: None,
            },
            &BrowseOptions::default(),
        )
        .await
        .unwrap();
    assert!(!first.read_only && first.next_page_token.is_some());
    let second = provider
        .browse(
            &decimals,
            &PageRequest {
                page_size: 1,
                page_token: first.next_page_token,
            },
            &BrowseOptions::default(),
        )
        .await
        .unwrap();
    assert!(second.read_only);
    assert!(matches!(&second.rows[0][0].value, Value::Unsupported { text, .. } if text == "NaN"));
    let table = temp_table_ref(&*session, "d03_times").await;
    assert_eq!(
        delete_key(&*session, table, Value::Time(time::Time::MIDNIGHT))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert_eq!(
        sql(&*session, "SELECT count(*) FROM d03_times").await[0][0].value,
        Value::Int(2)
    );
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
#[allow(clippy::too_many_lines)] // One restricted fixture covers all mutation entry points.
async fn table_replacement_and_per_operation_permissions() {
    use sqarvo_driver_api::{
        BrowseOptions, ColumnChange, RowChange, RowChangeCancel, RowChangeRequest, RowKey,
    };
    let session = connect("postgres").await;
    let provider = session.table_data().unwrap();
    sql(
        &*session,
        "CREATE TEMP TABLE d03_change (k int PRIMARY KEY, marker text)",
    )
    .await;
    sql(&*session, "INSERT INTO d03_change VALUES (1, 'old')").await;
    let table = temp_table_ref(&*session, "d03_change").await;
    assert_eq!(
        delete_key(&*session, table.clone(), Value::Int(1))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert!(
        !provider
            .browse(&table, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    sql(&*session, "REVOKE DELETE ON d03_change FROM CURRENT_USER").await;
    sql(
        &*session,
        "REVOKE UPDATE, INSERT ON d03_change FROM CURRENT_USER",
    )
    .await;
    sql(
        &*session,
        "GRANT UPDATE (marker) ON d03_change TO CURRENT_USER",
    )
    .await;
    assert!(
        provider
            .browse(&table, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    assert_eq!(
        delete_key(&*session, table.clone(), Value::Int(1))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TABLE_DATA_PERMISSION_DENIED
    );
    let updated = provider
        .apply_row_changes(
            RowChangeRequest {
                object: table.clone(),
                changes: vec![RowChange::Update {
                    key: RowKey::new(vec![Value::Int(1)]),
                    changes: vec![ColumnChange {
                        column: "marker".to_owned(),
                        value: Value::Text("updated".to_owned()),
                    }],
                    expected_rows_affected: 1,
                }],
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    let report = provider
        .insert_rows(sqarvo_driver_api::InsertRowsRequest::new(
            table.clone(),
            vec![sqarvo_driver_api::InsertRow::new(vec![ColumnChange {
                column: "k".to_owned(),
                value: Value::Int(2),
            }])],
        ))
        .await
        .unwrap();
    assert!(report.rolled_back);
    assert_eq!(
        report.results[0].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_PERMISSION_DENIED)
    );
    sql(&*session, "ALTER TABLE d03_change RENAME TO d03_previous").await;
    sql(
        &*session,
        "CREATE TEMP TABLE d03_change (k int PRIMARY KEY, marker text)",
    )
    .await;
    sql(
        &*session,
        "INSERT INTO d03_change VALUES (1, 'replacement')",
    )
    .await;
    assert!(
        provider
            .browse(&table, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    assert_eq!(
        delete_key(&*session, table, Value::Int(1))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    assert_eq!(
        sql(&*session, "SELECT marker FROM d03_change").await[0][0].value,
        Value::Text("replacement".to_owned())
    );
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
#[allow(clippy::too_many_lines)] // Keep both sessions and both name swaps visible in one native scenario.
async fn metadata_snapshot_keeps_one_relation_during_a_name_swap() {
    use sqarvo_driver_api::metadata::{MetadataRead, SchemaObjectPage};

    let reader = connect("postgres").await;
    let ddl = connect("postgres").await;
    let schema = format!("d03_meta_{}", uuid::Uuid::new_v4().simple());
    for statement in [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE TABLE {schema}.target (original_id int PRIMARY KEY CHECK (original_id > 0), parent_id int REFERENCES {schema}.target(original_id))"
        ),
        format!("CREATE TABLE {schema}.replacement (other_id int PRIMARY KEY)"),
    ] {
        sql(&*ddl, &statement).await;
    }

    let snapshot = reader
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::RepeatableRead,
            read_only: true,
        })
        .await
        .unwrap();
    let catalog = ObjectRef {
        session_id: reader.session_id(),
        qualified_name: QualifiedName::new(Some("postgres".to_owned()), None, &schema),
        kind: ObjectKind::Schema,
    };
    let metadata = reader.metadata().unwrap();
    let read = MetadataRead::new(QueryId::new());
    let page = SchemaObjectPage {
        tables: vec!["target".to_owned()],
        after: None,
        limit: 1,
    };
    let objects = metadata
        .schema_objects(&catalog, &page, &read)
        .await
        .unwrap();
    let object = ObjectRef {
        session_id: reader.session_id(),
        qualified_name: objects[0].qualified_name.clone(),
        kind: objects[0].kind.clone(),
    };
    let columns = metadata.describe_columns(&object, &read).await.unwrap();
    assert_eq!(columns[0].column.name, "original_id");

    for (old, new) in [("target", "parked"), ("replacement", "target")] {
        sql(
            &*ddl,
            &format!("ALTER TABLE {schema}.{old} RENAME TO {new}"),
        )
        .await;
    }
    sql(
        &*ddl,
        &format!("ALTER TABLE {schema}.parked RENAME COLUMN original_id TO renamed_id"),
    )
    .await;
    let current = table_ref(&*ddl, &schema, "target");
    assert_eq!(
        ddl.metadata()
            .unwrap()
            .primary_key(&current)
            .await
            .unwrap()
            .columns[0]
            .name,
        "other_id"
    );

    let primary = metadata.primary_key_for_read(&object, &read).await.unwrap();
    let indexes = metadata.index_details(&object, &read).await.unwrap();
    assert_eq!(primary.columns[0].name, "original_id");
    assert_eq!(indexes[0].parts[0].name.as_deref(), Some("original_id"));
    let foreign_keys = metadata.foreign_keys(&object, &read).await.unwrap();
    assert_eq!(foreign_keys[0].columns[0].local, "parent_id");
    let definition = metadata
        .native_table_ddl(&object, &read)
        .await
        .unwrap()
        .ddl
        .unwrap();
    assert!(
        definition
            .text
            .contains(&format!("REFERENCES {schema}.target (original_id)"))
    );
    assert!(definition.text.contains("PRIMARY KEY (original_id)"));
    assert!(!definition.text.contains("renamed_id"));
    let constraint_snapshot = metadata.table_constraints(&object, &read).await.unwrap();
    let check = constraint_snapshot
        .constraints
        .iter()
        .find(|constraint| constraint.kind == sqarvo_driver_api::metadata::ConstraintKind::Check)
        .unwrap();
    assert_eq!(check.columns.as_deref().unwrap(), ["original_id"]);
    assert!(check.check_expression.is_none());
    assert!(
        !definition
            .text
            .contains(&format!("REFERENCES {schema}.parked"))
    );

    sql(
        &*ddl,
        &format!("ALTER TABLE {schema}.parked RENAME COLUMN renamed_id TO original_id"),
    )
    .await;
    for (old, new) in [("target", "replacement"), ("parked", "target")] {
        sql(
            &*ddl,
            &format!("ALTER TABLE {schema}.{old} RENAME TO {new}"),
        )
        .await;
    }
    let constraints = metadata.table_constraints(&object, &read).await.unwrap();
    assert_eq!(constraints.foreign_keys[0].columns[0].local, "parent_id");
    let definition = metadata
        .native_table_ddl(&object, &read)
        .await
        .unwrap()
        .ddl
        .unwrap();
    assert!(definition.text.contains("original_id"));

    assert_eq!(
        metadata.primary_key_for_read(&object, &read).await.unwrap(),
        primary
    );
    reader.rollback_transaction(&snapshot).await.unwrap();
    sql(&*ddl, &format!("DROP SCHEMA {schema} CASCADE")).await;
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn schema_rename_during_native_write_keeps_target_identity() {
    use sqarvo_driver_api::BrowseOptions;
    let writer = connect("postgres").await;
    let ddl = connect("postgres").await;
    let probe = connect("postgres").await;
    let locker = connect("postgres").await;
    let tag = uuid::Uuid::new_v4().simple();
    let source = format!("d03_a_{tag}");
    let backup = format!("d03_b_{tag}");
    let other = format!("d03_c_{tag}");
    let writer_pid = sql(&*writer, "SELECT pg_catalog.pg_backend_pid()").await;
    let Value::Int(writer_pid) = writer_pid[0][0].value else {
        panic!("expected backend ID")
    };
    for statement in [
        format!("CREATE SCHEMA {source}"),
        format!("CREATE SCHEMA {other}"),
        format!("CREATE TABLE {source}.same (k int PRIMARY KEY, marker text)"),
        format!("CREATE TABLE {other}.same (k int PRIMARY KEY, marker text)"),
        format!("INSERT INTO {source}.same VALUES (1, 'original')"),
        format!("INSERT INTO {other}.same VALUES (1, 'replacement')"),
    ] {
        sql(&*ddl, &statement).await;
    }
    let table = table_ref(&*writer, &source, "same");
    writer
        .table_data()
        .unwrap()
        .browse(&table, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    // Hold a native row lock rather than placing an artificial trigger on a
    // table that the grid intentionally treats as unsafe to edit.
    let blocker = locker
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    sql(
        &*locker,
        &format!("SELECT k FROM {source}.same WHERE k = 1 FOR UPDATE"),
    )
    .await;
    let locker_pid = sql(&*locker, "SELECT pg_catalog.pg_backend_pid()").await;
    let Value::Int(locker_pid) = locker_pid[0][0].value else {
        panic!("expected lock holder backend ID");
    };
    let (outcome, renamed) = tokio::join!(delete_key(&*writer, table, Value::Int(1)), async {
        timeout(Duration::from_secs(6), async {
            loop {
                let rows = sql(
                    &*probe,
                    &format!(
                        "SELECT {locker_pid} = ANY(pg_catalog.pg_blocking_pids({writer_pid}))"
                    ),
                )
                .await;
                if rows[0][0].value == Value::Bool(true) {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        sql(&*ddl, "SET lock_timeout = '750ms'").await;
        let renamed = ddl
            .execute(request(&format!(
                "ALTER SCHEMA {source} RENAME TO {backup}"
            )))
            .await;
        if renamed.is_ok() {
            sql(&*ddl, &format!("ALTER SCHEMA {other} RENAME TO {source}")).await;
        }
        locker.commit_transaction(&blocker).await.unwrap();
        renamed.is_ok()
    });
    let replacement_schema = if renamed { &source } else { &other };
    let original_schema = if renamed { &backup } else { &source };
    let replacement = sql(
        &*ddl,
        &format!("SELECT marker FROM {replacement_schema}.same"),
    )
    .await;
    assert_eq!(
        replacement[0][0].value,
        Value::Text("replacement".to_owned())
    );
    if renamed {
        assert_eq!(outcome.unwrap_err().code(), ErrorCode::SCHEMA_STALE);
        let original = sql(&*ddl, &format!("SELECT marker FROM {original_schema}.same")).await;
        assert_eq!(original[0][0].value, Value::Text("original".to_owned()));
    } else {
        assert_eq!(outcome.unwrap().rows_affected(), 1);
    }
    sql(&*ddl, &format!("DROP SCHEMA {original_schema} CASCADE")).await;
    sql(&*ddl, &format!("DROP SCHEMA {replacement_schema} CASCADE")).await;
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn returning_settlement_survives_read_failure_and_cancellation_race() {
    let writer = connect("postgres").await;
    let probe = connect("postgres").await;
    let schema = format!("d03_receipt_{}", uuid::Uuid::new_v4().simple());
    let table = format!("{schema}.receipt");
    sql(&*writer, &format!("CREATE SCHEMA {schema}")).await;
    sql(
        &*writer,
        &format!("CREATE TABLE {table} (id int PRIMARY KEY)"),
    )
    .await;
    let mut paged = request(&format!(
        "INSERT INTO {table} VALUES (1), (2), (3) RETURNING id"
    ));
    paged.max_rows = Some(1);
    let query = paged.query_id;
    let start = writer.execute(paged).await.unwrap();
    assert_eq!(start.statements[0].rows_affected, Some(3));
    let batch = start.first_batch.unwrap();
    assert!(batch.has_more);
    writer
        .fetch(&query, 0, batch.next_cursor.as_deref(), 2)
        .await
        .unwrap();

    let error = writer.execute(request(&format!(
        "SELECT 1; INSERT INTO {table} VALUES (4) RETURNING ('1' || repeat('0', 70000))::numeric; INSERT INTO {table} VALUES (5)"
    ))).await.unwrap_err();
    assert_eq!(
        error.code(),
        ErrorCode::from_static("postgresql.result_unreadable")
    );
    assert_eq!(error.statement_failure().unwrap().completed_statements, 2);
    assert!(error.message().contains('1'));
    let count = sql(&*probe, &format!("SELECT count(*) FROM {table}")).await;
    assert_eq!(count[0][0].value, Value::Int(4));
    sql(&*writer, "CREATE FUNCTION pg_temp.d03_ignore_cancel() RETURNS int LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_catalog.pg_sleep(20); RETURN 100; EXCEPTION WHEN query_canceled THEN RETURN 6; END $$").await;
    let statement = request(&format!(
        "INSERT INTO {table} VALUES (pg_temp.d03_ignore_cancel()) RETURNING id"
    ));
    let query = statement.query_id;
    let (result, ()) = tokio::join!(writer.execute(statement), async {
        sleep(Duration::from_millis(400)).await;
        writer.cancel(&query).await.unwrap();
    },);
    let completed = result.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(completed.statements[0].rows_affected, Some(1));
    assert_eq!(
        completed.first_batch.unwrap().rows[0][0].value,
        Value::Int(6)
    );
    assert_eq!(
        sql(&*probe, &format!("SELECT count(*) FROM {table}")).await[0][0].value,
        Value::Int(5)
    );
    assert_eq!(
        writer
            .execute(request("SELECT 1"))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::from_static("postgresql.session_closed")
    );
    sql(&*probe, &format!("DROP SCHEMA {schema} CASCADE")).await;
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn native_frame_limit_and_idle_cursor_retirement() {
    let session = connect("postgres").await;
    let error = session
        .execute(request("SELECT repeat('x', 5 * 1024 * 1024)"))
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        ErrorCode::from_static("postgresql.outcome_unknown")
    );
    assert!(error.message().contains("native frame limit"));
    assert!(session.execute(request("SELECT 1")).await.is_err());

    let session = connect("postgres").await;
    let mut statement = request("SELECT i, repeat('x', 500) FROM generate_series(1, 100000) AS i");
    statement.max_rows = Some(1);
    statement.timeout = Some(Duration::from_millis(750));
    let start = session.execute(statement).await.unwrap();
    assert!(start.first_batch.unwrap().has_more);
    sleep(Duration::from_millis(1250)).await;
    let result = timeout(Duration::from_secs(6), session.execute(request("SELECT 1")))
        .await
        .unwrap();
    if let Err(error) = result {
        assert_eq!(
            error.code(),
            ErrorCode::from_static("postgresql.session_closed")
        );
    }
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn local_bind_encoding_rejection_preserves_transactions() {
    let session = connect("postgres").await;
    sql(&*session, "CREATE TEMP TABLE d03_bind (v smallint)").await;
    let options = TransactionOptions {
        isolation: IsolationLevel::ReadCommitted,
        read_only: false,
    };
    let tx = session.begin_transaction(options).await.unwrap();
    sql(&*session, "INSERT INTO d03_bind VALUES (17)").await;
    for (statement, value) in [
        ("INSERT INTO d03_bind VALUES ($1)", Value::Int(32_768)),
        ("SELECT $1::integer", Value::Int(i64::MAX)),
        ("SELECT $1::oid", Value::UInt(u64::MAX)),
        ("SELECT $1::real", Value::Float(0.1)),
        (
            "SELECT $1::time",
            Value::Time(time::Time::from_hms_nano(0, 0, 0, 1).unwrap()),
        ),
        (
            "SELECT $1::numeric",
            Value::Decimal(sqarvo_driver_api::Decimal::new("1", 65_537).unwrap()),
        ),
    ] {
        let error = session
            .execute_parameterized(ParameterizedExecuteRequest {
                query_id: QueryId::new(),
                sql: statement.to_owned(),
                params: vec![value],
                max_rows: None,
                timeout: Some(Duration::from_secs(5)),
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.category(),
            sqarvo_common::ErrorCategory::InvalidArgument
        );
        assert_eq!(
            error.code(),
            ErrorCode::from_static("postgresql.invalid_value")
        );
        assert_eq!(
            session.session_context().await.unwrap().transaction_open,
            Some(true)
        );
    }
    session.commit_transaction(&tx).await.unwrap();
    assert_eq!(
        sql(&*session, "SELECT v FROM d03_bind").await[0][0].value,
        Value::Int(17)
    );

    let tx = session.begin_transaction(options).await.unwrap();
    sql(&*session, "INSERT INTO d03_bind VALUES (18)").await;
    let rows = session
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id: QueryId::new(),
            sql: "INSERT INTO d03_bind VALUES ($1) RETURNING v".to_owned(),
            params: vec![Value::Int(-32_768)],
            max_rows: None,
            timeout: None,
        })
        .await
        .unwrap();
    assert_eq!(rows.statements[0].rows_affected, Some(1));
    session.rollback_transaction(&tx).await.unwrap();
    let rows = sql(&*session, "SELECT v FROM d03_bind").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0].value, Value::Int(17));
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn keyset_cursor_rejects_a_replaced_primary_key_on_the_same_table() {
    use sqarvo_driver_api::BrowseOptions;
    let session = connect("postgres").await;
    let provider = session.table_data().unwrap();
    sql(
        &*session,
        "CREATE TEMP TABLE d03_page_key (a int NOT NULL, b int NOT NULL, PRIMARY KEY (a))",
    )
    .await;
    sql(
        &*session,
        "INSERT INTO d03_page_key VALUES (1,4), (2,2), (3,1)",
    )
    .await;
    let table = temp_table_ref(&*session, "d03_page_key").await;
    let native = "SELECT c.oid, c.relnamespace, c.relfilenode FROM pg_catalog.pg_class c WHERE c.oid = 'pg_temp.d03_page_key'::pg_catalog.regclass";
    let before = sql(&*session, native).await;
    let options = BrowseOptions::default();
    let page = PageRequest {
        page_size: 1,
        page_token: None,
    };
    let old = provider.browse(&table, &page, &options).await.unwrap();
    assert_eq!(old.rows[0][0].value, Value::Int(1));
    assert!(old.next_page_token.is_some());
    sql(&*session, "ALTER TABLE d03_page_key DROP CONSTRAINT d03_page_key_pkey, ADD CONSTRAINT d03_page_key_pkey PRIMARY KEY (b)").await;
    assert_eq!(sql(&*session, native).await, before);
    let error = provider
        .browse(
            &table,
            &PageRequest {
                page_token: old.next_page_token,
                ..page.clone()
            },
            &options,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_CURSOR_INVALID);

    let new = provider.browse(&table, &page, &options).await.unwrap();
    assert_eq!(new.rows[0][0].value, Value::Int(3));
    assert!(new.next_page_token.is_some());
    let next = provider
        .browse(
            &table,
            &PageRequest {
                page_token: new.next_page_token,
                ..page
            },
            &options,
        )
        .await
        .unwrap();
    assert_eq!(next.rows[0][0].value, Value::Int(2));
}

#[tokio::test]
#[ignore = "requires a temporary PostgreSQL cluster"]
async fn parenthesized_large_reads_stream_and_writes_settle_before_paging() {
    let session = connect("postgres").await;
    let mut statement =
        request("(SELECT i, repeat('x', 1024) FROM generate_series(1, 2601) AS i) ORDER BY i");
    statement.max_rows = Some(17);
    let id = statement.query_id;
    let start = session.execute(statement).await.unwrap();
    let mut batch = start.first_batch.unwrap();
    let mut expected = 1;
    loop {
        assert!(batch.rows.len() <= 17);
        for row in &batch.rows {
            assert_eq!(row[0].value, Value::Int(expected));
            assert!(matches!(&row[1].value, Value::Text(text) if text.len() == 1024));
            expected += 1;
        }
        if !batch.has_more {
            break;
        }
        batch = session
            .fetch(&id, 0, batch.next_cursor.as_deref(), 17)
            .await
            .unwrap();
    }
    assert_eq!(expected, 2602);

    sql(&*session, "CREATE TEMP TABLE d03_parens (id int)").await;
    let mut statement = request(
        "(WITH written AS (INSERT INTO d03_parens VALUES (1),(2),(3) RETURNING id) SELECT id FROM written WHERE id < 3 ORDER BY id)",
    );
    statement.max_rows = Some(1);
    let id = statement.query_id;
    let start = session.execute(statement).await.unwrap();
    assert_eq!(start.statements[0].rows_affected, None);
    let batch = start.first_batch.unwrap();
    assert!(batch.has_more);
    assert_eq!(batch.rows[0][0].value, Value::Int(1));
    let tail = session
        .fetch(&id, 0, batch.next_cursor.as_deref(), 2)
        .await
        .unwrap();
    assert_eq!(tail.rows.len(), 1);
    assert_eq!(tail.rows[0][0].value, Value::Int(2));
    assert!(!tail.has_more);
    assert_eq!(
        sql(&*session, "SELECT count(*) FROM d03_parens").await[0][0].value,
        Value::Int(3)
    );

    let insert = session
        .execute(request(
            "WITH selected AS (SELECT 4) INSERT INTO d03_parens SELECT * FROM selected RETURNING id",
        ))
        .await
        .unwrap();
    assert_eq!(insert.statements[0].rows_affected, Some(1));
    let two_writes = session
        .execute(request(
            "WITH removed AS (DELETE FROM d03_parens WHERE id < 3) DELETE FROM d03_parens WHERE id = 4; SELECT 1",
        ))
        .await
        .unwrap();
    assert_eq!(two_writes.statements[0].rows_affected, None);
    assert_eq!(
        sql(&*session, "SELECT id FROM d03_parens").await[0][0].value,
        Value::Int(3)
    );

    sql(&*session, "INSERT INTO d03_parens VALUES (5),(6),(7)").await;
    let create = session
        .execute(request(
            "CREATE TEMP TABLE d03_created AS WITH removed AS (DELETE FROM d03_parens RETURNING id) SELECT id FROM removed WHERE id < 6",
        ))
        .await
        .unwrap();
    assert_eq!(create.statements[0].rows_affected, None);
    assert_eq!(
        sql(&*session, "SELECT count(*) FROM d03_parens").await[0][0].value,
        Value::Int(0)
    );
    assert_eq!(
        sql(&*session, "SELECT id FROM d03_created ORDER BY id")
            .await
            .into_iter()
            .map(|row| row[0].value.clone())
            .collect::<Vec<_>>(),
        [Value::Int(3), Value::Int(5)]
    );
}
