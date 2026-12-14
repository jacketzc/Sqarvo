use super::*;
use serde_json::json;
use sqarvo_common::TransactionId;
use sqarvo_driver_api::{ResultBatch, StatementSummary};

fn update(condition: &serde_json::Value) -> WritePlan {
    WritePlan::decode(
        json!({
            "operation": "update", "connection_alias": "fixture", "database": "d03_write_75633715",
            "schema": FIXTURE_SCHEMA,
            "table": "Mixed\"Table", "changes": {"body": "bound ' value; --"},
            "conditions": [condition]
        }),
        None,
    )
    .unwrap()
}

fn types() -> BTreeMap<String, u32> {
    BTreeMap::from([("id".to_owned(), 23), ("body".to_owned(), 1043)])
}

#[test]
fn requires_exact_database_and_schema_and_quotes_identifiers() {
    let plan = update(&json!({"column": "id", "operator": "eq", "value": 17}));
    let schema = "Fixture.Schema";
    assert!(Target::new(&plan, "other", schema).is_err());
    for invalid in [
        "",
        "pg_temp",
        "pg_catalog",
        "information_schema",
        "x\x00",
        &"x".repeat(64),
    ] {
        assert!(Target::new(&plan, &plan.database, invalid).is_err());
    }

    let target = Target::new(&plan, &plan.database, schema).unwrap();
    let qualified = target.qualified();
    assert_eq!(qualified, r#""Fixture.Schema"."Mixed""Table""#);
    let rendered = render(&plan.action, &qualified, &types()).unwrap();
    assert_eq!(
        rendered.dml.sql,
        r#"UPDATE ONLY "Fixture.Schema"."Mixed""Table" SET "body" = $1::pg_catalog.text WHERE "id" OPERATOR(pg_catalog.=) $2::pg_catalog.int4"#
    );
    assert_eq!(
        rendered.dml.params,
        [text("bound ' value; --"), Value::Int(17)]
    );
    let scope = rendered.scope_statement(&qualified, 50).unwrap();
    assert!(scope.sql.contains("IS NOT TRUE"));
    assert!(scope.sql.contains("LIMIT 51"));
    assert_eq!(scope.params, [Value::Int(17)]);
}

#[test]
fn rejects_missing_grants_unknown_values_and_unbounded_scope() {
    let plan = update(&json!({"column": "id", "operator": "eq", "value": 4_294_967_296u64}));
    assert!(render(&plan.action, "target", &types()).is_err());
    let columns = ReferencedColumns::new(&plan.action).unwrap();
    assert!(
        columns
            .decode_metadata(&[Value::Int(1), Value::Bool(true), text("{}")])
            .is_err()
    );
    assert_eq!(
        columns
            .decode_metadata(&[Value::Int(2), Value::Bool(false), text("{}")])
            .unwrap_err()
            .category(),
        ErrorCategory::PermissionDenied,
    );
    for row in [
        [Value::Int(5), Value::Bool(false)],
        [Value::Int(21), Value::Bool(true)],
    ] {
        assert!(scope_from_row(&row, 20).unwrap().allowed_rows().is_err());
    }
    assert_eq!(
        scope_from_row(&[Value::Int(0), Value::Bool(true)], 20)
            .unwrap()
            .allowed_rows()
            .unwrap(),
        0,
    );
    assert!(scope_from_row(&[Value::Int(22), Value::Bool(true)], 20).is_err());
}

#[test]
fn requires_complete_native_execution_evidence() {
    let mut start = ExecutionStart::single(
        StatementSummary {
            index: 0,
            sql_preview: String::new(),
            columns: Vec::new(),
            rows_affected: Some(1),
            has_result_set: false,
            elapsed: None,
        },
        None,
    );
    assert_eq!(verify_dml(&start, 1).unwrap(), 1);
    assert!(verify_dml(&start, 0).is_err());
    start.statements[0].rows_affected = None;
    assert!(verify_dml(&start, 1).is_err());
    start.statements[0].has_result_set = true;
    start.first_batch = Some(ResultBatch {
        statement_index: 0,
        rows: vec![vec![Cell::truncated(Value::Int(1))]],
        has_more: false,
        next_cursor: None,
    });
    assert!(single_row(&start).is_none());
    start.first_batch.as_mut().unwrap().rows[0][0].truncated = false;
    assert!(single_row(&start).is_some());
    start.first_batch.as_mut().unwrap().has_more = true;
    assert!(single_row(&start).is_none());
    assert!(verify_dml(&start, 1).is_err());

    assert!(Purpose::Preview.transaction_options().read_only);
    assert!(!Purpose::Execute.transaction_options().read_only);
    let preview = Inspection {
        scope: WriteScope::Bounded(1),
        statement: None,
    };
    assert!(preview.into_statement().is_err());
}

const FIXTURE_DATABASE: &str = "d03_write_75633715";
const FIXTURE_SCHEMA: &str = "Fixture.Schema";

async fn open_fixture() -> (
    sqarvo_connection::SessionManager,
    sqarvo_connection::SessionSummary,
) {
    use sqarvo_driver_api::{ConnectionParams, DriverId, Secret, TlsMode};
    use sqarvo_drivers::DriverRegistry;
    use sqarvo_local_store::{CredentialStore, MemoryCredentialStore};
    use std::{env, fs, sync::Arc};

    let port = env::var("D03_WRITE_FIXTURE_PORT").unwrap().parse().unwrap();
    assert_ne!(port, 5432, "use the dedicated loopback fixture");
    let credentials = Arc::new(MemoryCredentialStore::new());
    let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
    let secret = Secret::new(env::var("D03_WRITE_FIXTURE_PASSWORD").unwrap());
    credentials.set(&reference, &secret).unwrap();
    let manager = sqarvo_connection::SessionManager::with_credential_store(
        Arc::new(DriverRegistry::with_builtin_drivers()),
        credentials,
    );
    let summary = manager
        .connect(
            "postgresql write test",
            ConnectionParams {
                driver_id: DriverId::new("postgresql").unwrap(),
                host: "127.0.0.1".into(),
                port,
                username: Some(FIXTURE_DATABASE.into()),
                database: Some(FIXTURE_DATABASE.into()),
                credential_ref: Some(reference),
                tls: TlsMode::VerifyFull,
                tls_server_name: Some("localhost".into()),
                properties: BTreeMap::from([(
                    "tls_ca_pem".into(),
                    fs::read_to_string(env::var_os("D03_WRITE_FIXTURE_CA").unwrap()).unwrap(),
                )]),
            },
        )
        .await
        .unwrap();
    (manager, summary)
}

fn fixture_plan(operation: &str, table: &str, data: serde_json::Value) -> WritePlan {
    let mut arguments = json!({
        "operation": operation, "connection_alias": "fixture", "database": FIXTURE_DATABASE,
        "schema": FIXTURE_SCHEMA, "table": table,
    });
    let serde_json::Value::Object(data) = data else {
        panic!("fixture data must be an object")
    };
    arguments.as_object_mut().unwrap().extend(data);
    WritePlan::decode(arguments, None)
        .unwrap_or_else(|error| panic!("fixture {operation} on {table}: {error}"))
}

async fn inspection(
    handle: &SessionHandle,
    plan: &WritePlan,
    purpose: Purpose,
) -> Result<Inspection> {
    inspect(
        handle,
        plan,
        FIXTURE_DATABASE,
        None,
        purpose,
        QueryId::new(),
        Instant::now() + std::time::Duration::from_secs(5),
    )
    .await
}

async fn read_native(handle: &SessionHandle, sql: &str) -> Vec<Value> {
    let probe = Probe {
        handle,
        query_id: QueryId::new(),
        deadline: Instant::now() + std::time::Duration::from_secs(5),
    };
    probe.row(sql, Vec::new()).await.unwrap()
}

async fn apply_native(
    handle: &SessionHandle,
    transaction: TransactionId,
    inspection: Inspection,
) -> u64 {
    let (sql, params, expected) = inspection.into_statement().unwrap();
    let start = handle
        .dispatch_parameterized(
            &transaction,
            ParameterizedExecuteRequest {
                query_id: QueryId::new(),
                sql,
                params,
                max_rows: None,
                timeout: Some(std::time::Duration::from_secs(5)),
            },
        )
        .unwrap()
        .await
        .unwrap();
    verify_dml(&start, expected).unwrap()
}

#[tokio::test]
#[ignore = "requires the D03 synthetic PostgreSQL database provisioned with postgresql_write_fixture.sql and a verified CA"]
async fn postgres_fixture_native_dml_and_rejections() {
    let (manager, summary) = open_fixture().await;
    let handle = manager.acquire(&summary.session_id).await.unwrap();
    let observer_summary = {
        // A separately authenticated physical connection observes settled visibility.
        let (other, summary) = open_fixture().await;
        (
            other.acquire(&summary.session_id).await.unwrap(),
            other,
            summary,
        )
    };
    let observer = &observer_summary.0;
    let tls_and_version = read_native(
        &handle,
        "SELECT ssl, pg_catalog.current_setting('server_version') FROM pg_catalog.pg_stat_ssl WHERE pid = pg_catalog.pg_backend_pid()",
    ).await;
    assert!(
        matches!(tls_and_version.as_slice(), [Value::Bool(true), Value::Text(version)] if !version.is_empty())
    );
    println!("fixture {tls_and_version:?}");

    verify_dml_visibility(&handle, observer).await;
    println!(
        "verified bound INSERT, UPDATE, DELETE, preview, native commit and rollback visibility"
    );
    verify_scope_rejections(&handle).await;
    println!("verified NULL-aware scope, whole-table refusal and the row limit");
    verify_dependency_rejections(&handle).await;
    println!("verified target, dependency and privilege refusals");
    verify_lock_conflict(&handle, observer).await;
    verify_failed_transaction(&handle, observer).await;
    println!("verified lock contention and failed native commit");

    manager.disconnect(&summary.connection_id).await.unwrap();
    observer_summary
        .1
        .disconnect(&observer_summary.2.connection_id)
        .await
        .unwrap();
}

async fn begin(handle: &SessionHandle, purpose: Purpose) -> TransactionId {
    handle
        .begin_transaction(purpose.transaction_options())
        .await
        .unwrap()
        .transaction_id
}

async fn rollback(handle: &SessionHandle, tx: TransactionId) {
    handle.rollback_isolated_transaction(&tx).await.unwrap();
}

async fn verify_dml_visibility(handle: &SessionHandle, observer: &SessionHandle) {
    let count = r#"SELECT pg_catalog.count(*) FROM "Fixture.Schema"."Mixed""Table" WHERE id = 17"#;
    let label = r#"SELECT body::text FROM "Fixture.Schema"."Mixed""Table" WHERE id = 17"#;
    let insert = fixture_plan(
        "insert",
        "Mixed\"Table",
        json!({"rows": [{"id": 17, "body": "a' ; --"}]}),
    );
    let preview = begin(handle, Purpose::Preview).await;
    let result = inspection(handle, &insert, Purpose::Preview).await.unwrap();
    assert_eq!(result.scope.allowed_rows().unwrap(), 1);
    assert!(result.into_statement().is_err());
    rollback(handle, preview).await;
    assert_eq!(read_native(observer, count).await, [Value::Int(0)]);

    let write = begin(handle, Purpose::Execute).await;
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let bound = bind_schema(
        handle,
        FIXTURE_DATABASE,
        FIXTURE_SCHEMA,
        QueryId::new(),
        deadline,
    )
    .await
    .unwrap();
    let result = inspect(
        handle,
        &insert,
        FIXTURE_DATABASE,
        Some(bound),
        Purpose::Execute,
        QueryId::new(),
        deadline,
    )
    .await
    .unwrap();
    assert_eq!(apply_native(handle, write, result).await, 1);
    assert_eq!(read_native(observer, count).await, [Value::Int(0)]);
    handle.dispatch_commit(write).unwrap().await.unwrap();
    assert_eq!(read_native(observer, label).await, [text("a' ; --")]);

    let write = begin(handle, Purpose::Execute).await;
    let change = update(&json!({"column": "id", "operator": "eq", "value": 17}));
    let result = inspection(handle, &change, Purpose::Execute).await.unwrap();
    assert_eq!(apply_native(handle, write, result).await, 1);
    handle.dispatch_commit(write).unwrap().await.unwrap();
    assert_eq!(
        read_native(observer, label).await,
        [text("bound ' value; --")]
    );

    let delete = fixture_plan(
        "delete",
        "Mixed\"Table",
        json!({"conditions": [{"column":"id","operator":"eq","value":17}]}),
    );
    let write = begin(handle, Purpose::Execute).await;
    let result = inspection(handle, &delete, Purpose::Execute).await.unwrap();
    assert_eq!(apply_native(handle, write, result).await, 1);
    rollback(handle, write).await;
    assert_eq!(read_native(observer, count).await, [Value::Int(1)]);

    let write = begin(handle, Purpose::Execute).await;
    let result = inspection(handle, &delete, Purpose::Execute).await.unwrap();
    assert_eq!(apply_native(handle, write, result).await, 1);
    handle.dispatch_commit(write).unwrap().await.unwrap();
    assert_eq!(read_native(observer, count).await, [Value::Int(0)]);
}

async fn verify_scope_rejections(handle: &SessionHandle) {
    let nullable = fixture_plan(
        "delete",
        "Mixed\"Table",
        json!({"conditions": [{"column": "body", "operator": "eq", "value": "first"}]}),
    );
    let preview = begin(handle, Purpose::Preview).await;
    let result = inspection(handle, &nullable, Purpose::Preview)
        .await
        .unwrap();
    assert!(matches!(result.scope, WriteScope::Bounded(1)));
    rollback(handle, preview).await;

    for (operator, expected) in [("is_not_null", "entire"), ("gte", "over")] {
        let target = if expected == "over" {
            "large_table"
        } else {
            "Mixed\"Table"
        };
        let condition = if operator == "gte" {
            json!({"column": "id", "operator": operator, "value": 1})
        } else {
            json!({"column": "id", "operator": operator})
        };
        let plan = fixture_plan("delete", target, json!({"conditions": [condition]}));
        let tx = begin(handle, Purpose::Execute).await;
        let result = inspection(handle, &plan, Purpose::Execute).await.unwrap();
        assert!(matches!(
            (expected, result.scope),
            ("entire", WriteScope::EntireTable(2)) | ("over", WriteScope::OverLimit(21))
        ));
        assert!(result.into_statement().is_err());
        rollback(handle, tx).await;
    }
}

async fn verify_dependency_rejections(handle: &SessionHandle) {
    for table in [
        "has_trigger",
        "has_rule",
        "fk_parent",
        "fk_child",
        "inherits_parent",
        "inherits_child",
        "has_default",
        "has_expression_index",
        "has_partial_index",
        "has_check",
        "has_domain",
        "has_identity",
        "has_generated",
        "has_policy",
        "a_view",
        "a_partitioned_table",
    ] {
        let plan = fixture_plan("insert", table, json!({"rows": [{"id": 17}]}));
        let tx = begin(handle, Purpose::Execute).await;
        let failure = inspection(handle, &plan, Purpose::Execute)
            .await
            .err()
            .unwrap();
        assert_eq!(
            failure.code(),
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "{table}: {failure}"
        );
        rollback(handle, tx).await;
    }

    let no_grant = fixture_plan(
        "update",
        "column_grants",
        json!({"changes":{"id": 17}, "conditions":[{"column":"id","operator":"eq","value":1}]}),
    );
    let tx = begin(handle, Purpose::Execute).await;
    let failure = inspection(handle, &no_grant, Purpose::Execute)
        .await
        .err()
        .unwrap();
    assert_eq!(failure.category(), ErrorCategory::PermissionDenied);
    rollback(handle, tx).await;

    let insert_only = fixture_plan("insert", "insert_only", json!({"rows": [{"id": 17}]}));
    let tx = begin(handle, Purpose::Execute).await;
    let failure = inspection(handle, &insert_only, Purpose::Execute)
        .await
        .err()
        .unwrap();
    assert_eq!(failure.category(), ErrorCategory::PermissionDenied);
    rollback(handle, tx).await;
}

async fn verify_lock_conflict(handle: &SessionHandle, observer: &SessionHandle) {
    let insert = fixture_plan("insert", "Mixed\"Table", json!({"rows": [{"id": 17}]}));
    let blocking = begin(observer, Purpose::Execute).await;
    assert_eq!(
        read_native(
            observer,
            r#"UPDATE "Fixture.Schema"."Mixed""Table" SET body = body WHERE id = 1 RETURNING id"#
        )
        .await,
        [Value::Int(1)]
    );
    let tx = begin(handle, Purpose::Execute).await;
    let failure = inspection(handle, &insert, Purpose::Execute)
        .await
        .err()
        .unwrap();
    assert!(matches!(
        failure.category(),
        ErrorCategory::Timeout | ErrorCategory::FailedPrecondition
    ));
    rollback(handle, tx).await;
    rollback(observer, blocking).await;
}

async fn verify_failed_transaction(handle: &SessionHandle, observer: &SessionHandle) {
    let insert = fixture_plan(
        "insert",
        "Mixed\"Table",
        json!({"rows": [{"id": 1, "body": "duplicate"}]}),
    );
    let tx = begin(handle, Purpose::Execute).await;
    let (sql, params, _) = inspection(handle, &insert, Purpose::Execute)
        .await
        .unwrap()
        .into_statement()
        .unwrap();
    let error = handle
        .execute_parameterized(ParameterizedExecuteRequest {
            query_id: QueryId::new(),
            sql,
            params,
            max_rows: None,
            timeout: Some(std::time::Duration::from_secs(5)),
        })
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::AlreadyExists);
    assert!(handle.commit_transaction(&tx).await.is_err());
    rollback(handle, tx).await;
    assert_eq!(
        read_native(
            observer,
            r#"SELECT body::text FROM "Fixture.Schema"."Mixed""Table" WHERE id = 1"#
        )
        .await,
        [text("first")]
    );
}
