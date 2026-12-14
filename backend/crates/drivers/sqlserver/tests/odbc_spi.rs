//! Driver SPI checks for Proxy's isolated Microsoft ODBC 18 environment.
#![cfg(feature = "odbc18")]

#[path = "native/common.rs"]
#[allow(dead_code)]
mod fixture;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use fixture::{Fixture, RESULTS, TRANSACTIONS};
use sqarvo_common::{ErrorCategory, ErrorCode, QueryId};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::{
    ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest, IsolationLevel,
    ParameterizedExecuteRequest, Secret, TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_sqlserver::SqlServerDriver;
use sqarvo_driver_testkit as testkit;

fn config(fixture: &Fixture) -> (ConnectionParams, Secret) {
    (
        ConnectionParams {
            driver_id: DriverId::new("sqlserver").unwrap(),
            host: "127.0.0.1".into(),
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

async fn session() -> Box<dyn DriverSession> {
    let (params, secret) = config(&Fixture::load());
    SqlServerDriver::new()
        .connect(&params, Some(&secret))
        .await
        .unwrap()
}

fn query(sql: &str, rows: u32) -> ExecuteRequest {
    ExecuteRequest {
        query_id: QueryId::new(),
        sql: sql.into(),
        max_rows: Some(rows),
        timeout: None,
    }
}

async fn scalar(session: &dyn DriverSession, sql: &str) -> Value {
    session
        .execute(query(sql, 1))
        .await
        .unwrap()
        .first_batch
        .unwrap()
        .rows
        .remove(0)
        .remove(0)
        .value
}

async fn execute(session: &dyn DriverSession, sql: &str) {
    session
        .execute(query(sql, 128))
        .await
        .unwrap_or_else(|error| panic!("fixture statement {sql:?}: {}", error.message()));
}

#[tokio::test]
#[ignore = "Proxy runs this against the isolated Driver 18 fixture"]
async fn connects_with_tls_and_reports_classified_failures() {
    let fixture = Fixture::load();
    let (mut params, secret) = config(&fixture);
    let driver = SqlServerDriver::new();
    let report = driver
        .test_connection(&params, Some(&secret))
        .await
        .unwrap();
    let version = report.server_version.as_deref().unwrap();
    assert!(report.reachable);
    assert_eq!(version, fixture::required("D04_SQLSERVER_VERSION"));
    println!("server_version={version}");
    let session = driver.connect(&params, Some(&secret)).await.unwrap();
    testkit::session_context_is_honest(&*session, Some(&fixture.database), true)
        .await
        .unwrap_or_else(|error| panic!("session context: {}", error.message()));
    let spid = scalar(&*session, "SELECT @@SPID").await;
    assert!(matches!(spid, Value::Int(_)));
    let bad_password = Secret::new("disposable-incorrect-password");
    let error = driver
        .test_connection(&params, Some(&bad_password))
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Unauthenticated);
    assert!(!error.message().contains(bad_password.expose()));
    params.tls_server_name = Some("wrong-host.invalid".into());
    let error = driver
        .test_connection(&params, Some(&secret))
        .await
        .unwrap_err();
    assert_eq!(error.code().as_str(), "sqlserver.tls_failed");
    testkit::close_is_idempotent_and_use_after_close_is_rejected(&*session)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Proxy runs this against the isolated Driver 18 fixture"]
async fn streams_fixture_and_settles_mixed_results() {
    let session = session().await;
    let (ordered_sql, typed_sql) = RESULTS.split_once("-- A second result set").unwrap();
    // Remove SET NOCOUNT so the first native statement exercises the streaming SPI path.
    let ordered_sql = ordered_sql.split_once("SET NOCOUNT ON;").unwrap().1;
    let typed_sql = typed_sql.split_once('\n').unwrap().1;
    let request = query(ordered_sql, 128);
    let id = request.query_id;
    let start = session.execute(request).await.unwrap();
    let mut batch = start.first_batch.unwrap();
    let mut expected = 1_i64;
    loop {
        assert!(batch.rows.len() <= 128);
        for row in &batch.rows {
            assert_eq!(row[0].value, Value::Int(expected));
            expected += 1;
        }
        let Some(cursor) = &batch.next_cursor else {
            assert!(!batch.has_more);
            break;
        };
        batch = session.fetch(&id, 0, Some(cursor), 128).await.unwrap();
    }
    assert_eq!(expected, 100_001);
    let typed = session
        .execute(query(typed_sql, 1))
        .await
        .unwrap()
        .first_batch
        .unwrap()
        .rows
        .remove(0);
    assert_eq!(
        typed[0].value,
        Value::Uuid("a3e69126-6bc4-4d9e-b7fc-e99cb4af782a".parse().unwrap())
    );
    let Value::Timestamp(timestamp) = typed[1].value else {
        panic!("expected datetimeoffset");
    };
    assert_eq!(timestamp.nanosecond(), 123_456_700);
    assert_eq!(timestamp.offset().whole_hours(), 3);
    for (index, expected) in [
        (2, "922337203685477.5807"),
        (3, "-922337203685477.5808"),
        (4, "0.99999999999999999999999999999999999999"),
    ] {
        let Value::Decimal(ref value) = typed[index].value else {
            panic!("expected exact decimal");
        };
        assert_eq!(value.to_string(), expected);
    }
    assert_eq!(typed[5].value, Value::Text("汉字😀".into()));
    assert_eq!(typed[6].value, Value::Text(String::new()));
    assert_eq!(typed[7].value, Value::Null);
    assert_eq!(typed[8].value, Value::Bytes(vec![0, 255, 7]));
    let value = Value::Text("值😀'".into());
    let bound = session
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id: QueryId::new(),
            sql: "SELECT CAST(? AS nvarchar(24))".into(),
            params: vec![value.clone()],
            max_rows: Some(1),
            timeout: None,
        })
        .await
        .unwrap();
    assert_eq!(bound.first_batch.unwrap().rows[0][0].value, value);
    testkit::smoke(
        &*session,
        "SELECT n FROM (VALUES (1), (2), (3)) AS d(n) ORDER BY n",
        2,
    )
    .await
    .unwrap();
    testkit::batch_drain_has_no_loss(
        &*session,
        "SELECT n FROM (VALUES (1),(2),(3),(4),(5)) AS d(n) ORDER BY n",
        2,
    )
    .await
    .unwrap();
    execute(
        &*session,
        "CREATE TABLE #spi_multi (n int NOT NULL); INSERT INTO #spi_multi VALUES (2)",
    )
    .await;
    testkit::multiple_statements_execute_sequentially(&*session, &testkit::MultiStatementFixture {
        script: "SELECT n FROM (VALUES (1),(2)) d(n) ORDER BY n\nGO\nUPDATE #spi_multi SET n = n\nGO\nSELECT n FROM #spi_multi".into(),
        statement_count: 3, first_result_rows: 2,
        failing_script: "UPDATE #spi_multi SET n = 3\nGO\nTHROW 51000, 'fixture error', 1\nGO\nUPDATE #spi_multi SET n = 4".into(),
        failed_index: 1, probe_sql: "SELECT n FROM #spi_multi".into(),
        probe_after_script: 2, probe_after_failure: 3,
    }).await.unwrap();
}

#[tokio::test]
#[ignore = "Proxy runs this against the isolated Driver 18 fixture"]
async fn cancellation_preserves_query_identity_and_connection() {
    let target = session().await;
    let unrelated = session().await;
    let spid = scalar(&*target, "SELECT @@SPID").await;
    let other_spid = scalar(&*unrelated, "SELECT @@SPID").await;
    assert_ne!(spid, other_spid);
    for sql in [
        "WAITFOR DELAY '00:00:20'; SELECT 43",
        "SELECT 1; WAITFOR DELAY '00:00:20'; SELECT 43",
    ] {
        let request = query(sql, 1);
        let id = request.query_id;
        let start = Instant::now();
        let (result, ()) = tokio::join!(target.execute(request), async {
            tokio::time::sleep(Duration::from_millis(750)).await;
            target.cancel(&QueryId::new()).await.unwrap();
            target.cancel(&id).await.unwrap();
        });
        assert_eq!(result.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
        assert!(start.elapsed() < Duration::from_secs(5));
        target.cancel(&id).await.unwrap();
        assert_eq!(scalar(&*target, "SELECT @@SPID").await, spid);
        assert_eq!(scalar(&*unrelated, "SELECT @@SPID").await, other_spid);
    }
    testkit::cancel_without_active_query_is_idempotent(&*target)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Proxy runs this against the isolated Driver 18 fixture"]
#[cfg(target_os = "linux")]
async fn reads_and_discards_large_fields_with_bounded_buffers() {
    let session = session().await;
    #[cfg(target_os = "linux")]
    let before = fixture::peak_resident_kib();
    testkit::oversized_cell_is_truncated(&*session, fixture::LOB_QUERY)
        .await
        .unwrap();
    let request = query(
        "SELECT REPLICATE(CAST(N'汉😀' AS nvarchar(MAX)), 5592406); SELECT 73",
        1,
    );
    let id = request.query_id;
    let start = session.execute(request).await.unwrap();
    let first = start.first_batch.unwrap();
    assert!(first.rows[0][0].truncated);
    let count = first.rows[0][0].value.clone();
    let Value::Text(text) = count else {
        panic!("expected Unicode text");
    };
    assert!(text.len() <= sqarvo_driver_api::DEFAULT_MAX_CELL_BYTES);
    let next = session.fetch(&id, 1, None, 1).await.unwrap();
    assert_eq!(next.rows[0][0].value, Value::Int(73));
    #[cfg(target_os = "linux")]
    {
        let growth = fixture::peak_resident_kib().saturating_sub(before);
        println!("peak_growth_kib={growth}");
        assert!(growth < fixture::LOB_BYTES / 2048);
    }
}

#[tokio::test]
#[ignore = "Proxy runs this against the isolated Driver 18 fixture"]
async fn observes_transaction_terminal_states_on_the_physical_session() {
    let session = session().await;
    let script = query(TRANSACTIONS, 1);
    let cancellation = QueryCancellation::new(script.query_id);
    session
        .dispatch_script(script, cancellation)
        .unwrap()
        .await
        .unwrap();
    let probe = testkit::TransactionProbe {
        create_table: "CREATE TABLE #spi_tx (n int NOT NULL PRIMARY KEY)",
        insert_row: "INSERT INTO #spi_tx VALUES (1)",
        count_rows: "SELECT COUNT(*) FROM #spi_tx",
        drop_table: "DROP TABLE IF EXISTS #spi_tx",
    };
    testkit::transaction_commit_and_rollback_are_atomic(&*session, &probe)
        .await
        .unwrap_or_else(|error| panic!("transaction conformance: {}", error.message()));
    testkit::commit_and_rollback_are_idempotent(&*session)
        .await
        .unwrap();
    testkit::begin_is_rejected_while_transaction_is_open(&*session)
        .await
        .unwrap();
    testkit::unknown_transaction_is_not_silently_accepted(&*session, &probe)
        .await
        .unwrap();
    execute(
        &*session,
        "CREATE TABLE #spi_doomed (n int PRIMARY KEY); INSERT INTO #spi_doomed VALUES (1); SET XACT_ABORT ON",
    ).await;
    let options = TransactionOptions {
        read_only: false,
        isolation: IsolationLevel::Unspecified,
    };
    let id = session.begin_transaction(options).await.unwrap();
    execute(&*session, "INSERT INTO #spi_doomed VALUES (2)").await;
    let bad = "BEGIN TRY INSERT INTO #spi_doomed VALUES (1); END TRY \
               BEGIN CATCH SELECT CONVERT(int, XACT_STATE()) AS transaction_state; END CATCH";
    let error = session.execute(query(bad, 128)).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
    assert_eq!(
        session.commit_transaction(&id).await.unwrap_err().code(),
        ErrorCode::TRANSACTION_FAILED
    );
    session.rollback_transaction(&id).await.unwrap();
    assert_eq!(scalar(&*session, "SELECT @@TRANCOUNT").await, Value::Int(0));
    assert_eq!(
        scalar(&*session, "SELECT COUNT(*) FROM #spi_doomed WHERE n = 2").await,
        Value::Int(0)
    );
    let id = session.begin_transaction(options).await.unwrap();
    execute(&*session, "BEGIN TRANSACTION").await;
    assert_eq!(
        session.commit_transaction(&id).await.unwrap_err().code(),
        ErrorCode::TRANSACTION_FAILED
    );
    session.rollback_transaction(&id).await.unwrap();
    let old = session.begin_transaction(options).await.unwrap();
    execute(&*session, "ROLLBACK TRANSACTION; BEGIN TRANSACTION").await;
    assert_eq!(
        session.commit_transaction(&old).await.unwrap_err().code(),
        ErrorCode::TRANSACTION_FAILED
    );
    assert_eq!(scalar(&*session, "SELECT @@TRANCOUNT").await, Value::Int(1));
    execute(&*session, "ROLLBACK TRANSACTION").await;
    check_isolation_restored(&*session).await;
}

async fn check_isolation_restored(session: &dyn DriverSession) {
    const ISOLATION_SQL: &str = "SELECT CAST(transaction_isolation_level AS int) FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
    let original = scalar(session, ISOLATION_SQL).await;
    assert_eq!(original, Value::Int(2));
    let override_options = TransactionOptions {
        read_only: false,
        isolation: IsolationLevel::ReadUncommitted,
    };
    for commit in [false, true] {
        let tx = session.begin_transaction(override_options).await.unwrap();
        assert_eq!(scalar(session, ISOLATION_SQL).await, Value::Int(1));
        if commit {
            session.commit_transaction(&tx).await.unwrap();
        } else {
            session.rollback_transaction(&tx).await.unwrap();
        }
        assert_eq!(scalar(session, ISOLATION_SQL).await, original);
    }
    let tx = session.begin_transaction(override_options).await.unwrap();
    execute(session, "ROLLBACK TRANSACTION").await;
    session.rollback_transaction(&tx).await.unwrap();
    let default = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Unspecified,
            ..override_options
        })
        .await
        .unwrap();
    assert_eq!(scalar(session, ISOLATION_SQL).await, original);
    session.rollback_transaction(&default).await.unwrap();
}

#[tokio::test]
#[ignore = "Proxy runs this against a disposable database with fixture DDL permissions"]
async fn reads_scoped_metadata_and_browses_with_native_sort_and_filter() {
    use sqarvo_driver_api::metadata::DdlSource;
    use sqarvo_driver_api::{
        NameMatch, ObjectFilter, ObjectKind, ObjectRef, PageRequest, QualifiedName,
    };

    let session = session().await;
    let catalog = session
        .session_context()
        .await
        .unwrap()
        .default_catalog
        .unwrap();
    let table = format!("d04_spi_{}", uuid::Uuid::new_v4().simple());
    let parent = format!("{table}_p");
    let schema_name = "sqarvo_fixture";
    let setup = format!(
        "CREATE TABLE {schema_name}.[{parent}] (id int UNIQUE NOT NULL, part int NOT NULL, PRIMARY KEY (id, part));
         CREATE TABLE {schema_name}.[{table}] (id int IDENTITY(7,2) PRIMARY KEY, parent_id int NULL REFERENCES {schema_name}.[{parent}](id), label nvarchar(12) DEFAULT N'值');
         CREATE INDEX ix_d04_label ON {schema_name}.[{table}](label DESC);
         INSERT INTO {schema_name}.[{table}](label) VALUES (N'甲'),(N'乙'),(N'甲');"
    );
    execute(&*session, &setup).await;

    let reference = |kind, schema, name: &str| ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(Some(catalog.clone()), schema, name),
        kind,
    };
    let schema = reference(ObjectKind::Schema, None, schema_name);
    let object = reference(ObjectKind::Table, Some(schema_name.into()), &table);
    let parent_object = reference(ObjectKind::Table, Some(schema_name.into()), &parent);
    let metadata = session.metadata().unwrap();
    let page = PageRequest {
        page_size: 1,
        page_token: None,
    };
    let filter = ObjectFilter {
        name: Some(NameMatch::Exact(table.clone())),
        kinds: vec![ObjectKind::Table],
    };
    let nodes = metadata
        .list_children_filtered(Some(schema.clone()), &filter, &page)
        .await
        .unwrap();
    assert_eq!(nodes.items[0].qualified_name, object.qualified_name);
    let columns = metadata.columns(&object).await.unwrap();
    assert_eq!(columns[2].original_type_name.as_deref(), Some("nvarchar"));
    let read = QueryCancellation::new(QueryId::new());
    assert_eq!(
        metadata.primary_key(&object).await.unwrap().column_names(),
        ["id"]
    );
    assert_eq!(
        metadata.foreign_keys(&object, &read).await.unwrap()[0]
            .target
            .name,
        parent
    );
    assert!(
        metadata
            .index_details(&object, &read)
            .await
            .unwrap()
            .iter()
            .any(|index| {
                index.name == "ix_d04_label" && index.parts[0].sort_order == Some("desc")
            })
    );
    let ddl = metadata.ddl(&object).await.unwrap();
    assert_eq!(ddl.source, DdlSource::Synthesized);
    assert!(ddl.text.contains("IDENTITY(7,2)"));

    check_rowcount_metadata(&*session, schema, &object, &parent_object).await;
    check_native_browse(&*session, &object, &page).await;
    check_browse_count_timeout(
        &*session,
        &object,
        &page,
        &format!("{schema_name}.[{table}]"),
    )
    .await;
    execute(
        &*session,
        &format!("DROP TABLE {schema_name}.[{table}]; DROP TABLE {schema_name}.[{parent}]"),
    )
    .await;
}

async fn check_rowcount_metadata(
    session: &dyn DriverSession,
    schema: sqarvo_driver_api::ObjectRef,
    table: &sqarvo_driver_api::ObjectRef,
    parent: &sqarvo_driver_api::ObjectRef,
) {
    use sqarvo_driver_api::{BrowseOptions, NameMatch, ObjectFilter, ObjectKind, PageRequest};

    execute(session, "SET ROWCOUNT 1").await;
    let metadata = session.metadata().unwrap();
    let filter = ObjectFilter {
        name: Some(NameMatch::Contains(table.qualified_name.name.clone())),
        kinds: vec![ObjectKind::Table],
    };
    let first = metadata
        .list_children_filtered(
            Some(schema.clone()),
            &filter,
            &PageRequest {
                page_size: 1,
                page_token: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items[0].qualified_name, table.qualified_name);
    let token = first
        .next_page_token
        .expect("the second table must remain visible");
    let second = metadata
        .list_children_filtered(
            Some(schema),
            &filter,
            &PageRequest {
                page_size: 1,
                page_token: Some(token),
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items[0].qualified_name, parent.qualified_name);
    assert!(second.next_page_token.is_none());
    assert_eq!(metadata.columns(table).await.unwrap().len(), 3);
    assert_eq!(
        metadata.primary_key(parent).await.unwrap().column_names(),
        ["id", "part"]
    );
    let browse = session.table_data().unwrap();
    let options = BrowseOptions::default();
    let first = browse
        .browse(
            table,
            &PageRequest {
                page_size: 1,
                page_token: None,
            },
            &options,
        )
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 1);
    assert!(first.has_more);
    let next = browse
        .browse(
            table,
            &PageRequest {
                page_size: 1,
                page_token: first.next_page_token,
            },
            &options,
        )
        .await
        .unwrap();
    assert_eq!(next.rows.len(), 1);
    assert_ne!(next.rows[0][0].value, first.rows[0][0].value);
    let result = session
        .execute(query(
            "SELECT n FROM (VALUES (1), (2)) AS d(n) ORDER BY n",
            4,
        ))
        .await
        .unwrap();
    let batch = result.first_batch.unwrap();
    assert_eq!(batch.rows.len(), 1);
    assert_eq!(batch.rows[0][0].value, Value::Int(1));
    assert!(!batch.has_more);
    execute(session, "SET ROWCOUNT 0").await;
}

async fn check_native_browse(
    session: &dyn DriverSession,
    object: &sqarvo_driver_api::ObjectRef,
    page: &sqarvo_driver_api::PageRequest,
) {
    use sqarvo_driver_api::table_data::{
        Filter, FilterCondition, FilterOperator, SortDirection, SortKey, TotalKind,
    };
    use sqarvo_driver_api::{BrowseOptions, PageRequest};
    let provider = session.table_data().unwrap();
    let sort = vec![SortKey {
        column: "id".into(),
        direction: SortDirection::Desc,
    }];
    let filter = Some(Filter::new(vec![FilterCondition {
        column: "label".into(),
        operator: FilterOperator::Eq,
        value: Some(Value::Text("甲".into())),
    }]));
    let options = BrowseOptions {
        sort,
        filter,
        include_total: true,
        ..BrowseOptions::default()
    };
    let first = provider.browse(object, page, &options).await.unwrap();
    assert_eq!(first.rows[0][0].value, Value::Int(11));
    assert_eq!(first.total_kind, TotalKind::Exact);
    assert_eq!(first.total_rows, Some(2));
    assert!(!first.read_only);
    let next = PageRequest {
        page_size: 1,
        page_token: first.next_page_token,
    };
    let second = provider.browse(object, &next, &options).await.unwrap();
    assert_eq!(second.rows[0][0].value, Value::Int(7));
    assert!(!second.has_more);
    let offset = BrowseOptions {
        offset: Some(1),
        ..options
    };
    let single = provider.browse(object, page, &offset).await.unwrap();
    assert_eq!(single.rows[0][0].value, Value::Int(7));
}

async fn check_browse_count_timeout(
    reader: &dyn DriverSession,
    object: &sqarvo_driver_api::ObjectRef,
    page: &sqarvo_driver_api::PageRequest,
    table: &str,
) {
    use sqarvo_driver_api::BrowseOptions;
    use sqarvo_driver_api::table_data::TotalKind;

    let spid = scalar(reader, "SELECT @@SPID").await;
    execute(reader, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").await;
    let writer = session().await;
    execute(
        &*writer,
        &format!(
            "BEGIN TRANSACTION; UPDATE {table} WITH (TABLOCKX) SET label = label WHERE id = 7"
        ),
    )
    .await;
    let options = BrowseOptions {
        include_total: true,
        total_timeout: Some(Duration::from_millis(150)),
        ..BrowseOptions::default()
    };
    let (result, ()) = tokio::join!(
        reader.table_data().unwrap().browse(object, page, &options),
        async {
            tokio::time::sleep(Duration::from_millis(900)).await;
            execute(&*writer, "ROLLBACK TRANSACTION").await;
        },
    );
    let batch = result.unwrap();
    assert_eq!(batch.rows.len(), 1);
    assert_eq!(batch.rows[0][0].value, Value::Int(7));
    assert!(batch.has_more);
    assert_eq!(batch.total_kind, TotalKind::Unknown);
    assert_eq!(batch.total_rows, None);
    assert!(batch.total_skipped);
    assert_eq!(scalar(reader, "SELECT @@SPID").await, spid);
    execute(reader, "SET TRANSACTION ISOLATION LEVEL READ COMMITTED").await;
}
