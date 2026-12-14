//! Run with Proxy's isolated ODBC 18 SQL Server fixture after wiring `TableDataProvider`.
#![cfg(feature = "odbc18")]

#[path = "native/common.rs"]
#[allow(dead_code)]
mod fixture;

use std::collections::BTreeMap;

use fixture::Fixture;
use sqarvo_common::{ErrorCategory, ErrorCode, QueryId};
use sqarvo_driver_api::table_data::{MAX_ROW_CHANGES_PER_BATCH, MAX_ROWS_PER_INSERT_BATCH};
use sqarvo_driver_api::{
    ChangeOutcome, ColumnChange, ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest,
    InsertRow, InsertRowsRequest, IsolationLevel, ObjectKind, ObjectRef, QualifiedName,
    QueryEditTarget, QueryWriteGuard, RowChange, RowChangeCancel, RowChangeRequest, RowKey, Secret,
    TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_sqlserver::SqlServerDriver;

async fn connect() -> Box<dyn DriverSession> {
    let fixture = Fixture::load();
    let params = ConnectionParams {
        driver_id: DriverId::new("sqlserver").unwrap(),
        host: "127.0.0.1".into(),
        port: fixture.port,
        database: Some(fixture.database),
        username: Some(fixture.user),
        credential_ref: None,
        tls: TlsMode::VerifyFull,
        tls_server_name: fixture.tls_name,
        properties: BTreeMap::new(),
    };
    let session = SqlServerDriver::new()
        .connect(&params, Some(&Secret::new(fixture.password)))
        .await
        .unwrap();
    let expected = fixture::required("D04_SQLSERVER_VERSION");
    let actual = scalar(
        &*session,
        "SELECT CONVERT(nvarchar(64), SERVERPROPERTY('ProductVersion'))",
    )
    .await;
    assert_eq!(actual, Value::Text(expected.clone()));
    println!("SQL Server row-write fixture product version {expected}");
    session
}

async fn run(session: &dyn DriverSession, sql: &str) -> sqarvo_driver_api::ExecutionStart {
    session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.into(),
            max_rows: Some(8),
            timeout: None,
        })
        .await
        .unwrap_or_else(|error| panic!("fixture statement {sql:?}: {}", error.message()))
}

async fn scalar(session: &dyn DriverSession, sql: &str) -> Value {
    run(session, sql)
        .await
        .first_batch
        .unwrap()
        .rows
        .remove(0)
        .remove(0)
        .value
}

async fn table_ref(session: &dyn DriverSession, name: String) -> ObjectRef {
    let catalog = session
        .session_context()
        .await
        .unwrap()
        .default_catalog
        .unwrap();
    ObjectRef {
        session_id: session.session_id(),
        qualified_name: QualifiedName::new(Some(catalog), Some("sqarvo_fixture".into()), name),
        kind: ObjectKind::Table,
    }
}

async fn table(session: &dyn DriverSession) -> (ObjectRef, String) {
    let name = format!("d04_rw_{}", uuid::Uuid::new_v4().simple());
    let sql = format!("[sqarvo_fixture].[{name}]");
    run(
        session,
        &format!(
            "CREATE TABLE {sql} (
            [tenant] int NOT NULL DEFAULT 41,
            [id] bigint IDENTITY(2147483650,2) NOT NULL,
            [display]]name] nvarchar(64) NOT NULL UNIQUE DEFAULT N'默认',
            [note] nvarchar(64) NULL DEFAULT N'default note',
            [version] rowversion,
            PRIMARY KEY ([tenant], [id])
         )"
        ),
    )
    .await;
    (table_ref(session, name).await, sql)
}

fn column(name: &str, value: Value) -> ColumnChange {
    ColumnChange {
        column: name.into(),
        value,
    }
}

fn insert_name(value: Value) -> InsertRow {
    InsertRow::new(vec![column("display]name", value)])
}

#[tokio::test]
#[ignore = "Proxy runs this against an isolated ODBC 18 fixture with table DDL permission"]
async fn native_identity_defaults_and_atomic_insert_savepoint() {
    let session = connect().await;
    let (object, sql) = table(&*session).await;
    let provider = session.table_data().unwrap();

    let text = "O'Brien; ? ] 雪";
    let inserted = provider
        .insert_rows(InsertRowsRequest::new(
            object.clone(),
            vec![
                InsertRow::new(vec![]),
                InsertRow::new(vec![
                    column("display]name", Value::Text(text.into())),
                    column("note", Value::Null),
                ]),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(inserted.rows_affected(), 2);
    for (row, id) in inserted.results.iter().zip([2_147_483_650, 2_147_483_652]) {
        assert_eq!(
            row.key,
            Some(RowKey::new(vec![Value::Int(41), Value::Int(id)]))
        );
    }
    assert_eq!(
        scalar(
            &*session,
            &format!("SELECT [note] FROM {sql} WHERE id=2147483650")
        )
        .await,
        Value::Text("default note".into())
    );
    assert_eq!(
        scalar(
            &*session,
            &format!("SELECT [note] FROM {sql} WHERE id=2147483652")
        )
        .await,
        Value::Null
    );
    assert_eq!(
        scalar(
            &*session,
            &format!("SELECT [display]]name] FROM {sql} WHERE id=2147483652")
        )
        .await,
        Value::Text(text.into())
    );

    let tx = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Unspecified,
            read_only: false,
        })
        .await
        .unwrap();
    run(
        &*session,
        &format!("INSERT INTO {sql} ([display]]name]) VALUES (N'outer')"),
    )
    .await;
    let report = provider
        .insert_rows(InsertRowsRequest::new(
            object.clone(),
            vec![
                insert_name(Value::Text("rolled back".into())),
                insert_name(Value::Text(text.into())),
                insert_name(Value::Null),
                insert_name(Value::Text("also rolled back".into())),
            ],
        ))
        .await
        .unwrap();
    assert!(report.rolled_back);
    assert_eq!(report.rows_affected(), 0);
    assert_eq!(report.inserted_rows(), 2);
    assert!(report.results.iter().all(|result| result.key.is_none()));
    assert_eq!(
        report.results[1].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_UNIQUE_VIOLATION)
    );
    assert_eq!(
        report.results[2].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION)
    );
    session.commit_transaction(&tx).await.unwrap();
    assert_eq!(
        scalar(&*session, &format!("SELECT COUNT(*) FROM {sql}")).await,
        Value::Int(3)
    );

    let row = InsertRow::new(vec![column("id", Value::Int(1))]);
    let report = provider
        .insert_rows(InsertRowsRequest::new(object, vec![row]))
        .await
        .unwrap();
    assert!(report.rolled_back);
    assert_eq!(
        report.results[0].outcome.error_code(),
        Some(ErrorCode::TABLE_DATA_COLUMN_NOT_INSERTABLE)
    );
    run(&*session, &format!("DROP TABLE {sql}")).await;
}

async fn original_value_proof(
    session: &dyn DriverSession,
    object: &ObjectRef,
    sql: &str,
    value_column: &str,
) -> QueryEditTarget {
    let metadata = session.metadata().unwrap();
    let version = scalar(
        session,
        &format!(
            "SELECT CONCAT(object_id,N':',CONVERT(nvarchar(23),create_date,121),
                N':',CONVERT(nvarchar(23),modify_date,121))
         FROM sys.tables WHERE object_id=OBJECT_ID(N'{sql}')"
        ),
    )
    .await;
    let Value::Text(version) = version else {
        panic!("Expected a native catalog version")
    };
    let origins = vec!["tenant".into(), "id".into(), value_column.into()];
    QueryEditTarget::from_origins(
        object.clone(),
        &metadata.columns(object).await.unwrap(),
        metadata.primary_key(object).await.unwrap(),
        &origins,
        version,
    )
    .unwrap()
}

fn note_update(
    object: &ObjectRef,
    key: RowKey,
    guard: Option<QueryWriteGuard>,
) -> RowChangeRequest {
    RowChangeRequest {
        object: object.clone(),
        changes: vec![RowChange::Update {
            key,
            changes: vec![column("note", Value::Text("updated".into()))],
            expected_rows_affected: 1,
        }],
        query_guard: guard,
    }
}

fn value_guard(target: QueryEditTarget, key: &RowKey, original: ColumnChange) -> QueryWriteGuard {
    QueryWriteGuard {
        target,
        originals: vec![vec![
            column("tenant", key.values[0].clone()),
            column("id", key.values[1].clone()),
            original,
        ]],
    }
}

fn delete_request(object: &ObjectRef, key: RowKey) -> RowChangeRequest {
    RowChangeRequest {
        object: object.clone(),
        changes: vec![RowChange::Delete {
            key,
            expected_rows_affected: 1,
        }],
        query_guard: None,
    }
}

fn fixture_key(id: i64) -> RowKey {
    RowKey::new(vec![Value::Int(41), Value::Int(id)])
}

#[tokio::test]
#[ignore = "Proxy runs this against an isolated ODBC 18 fixture with table DDL permission"]
async fn composite_keys_original_values_and_cancelled_batch() {
    let session = connect().await;
    let (object, sql) = table(&*session).await;
    let provider = session.table_data().unwrap();
    assert!(provider.supports_row_edits());
    assert!(provider.supports_row_change_cancellation());
    let insert = InsertRowsRequest::new(object.clone(), vec![InsertRow::new(vec![])]);
    let result = provider.insert_rows(insert).await.unwrap();
    let key = result.results[0].key.clone().unwrap();

    let proof = original_value_proof(&*session, &object, &sql, "note").await;
    let update = RowChange::Update {
        key: key.clone(),
        changes: vec![column("note", Value::Text("updated".into()))],
        expected_rows_affected: 0,
    };
    let guard = value_guard(
        proof,
        &key,
        column("note", Value::Text("default note".into())),
    );
    let request = RowChangeRequest {
        object: object.clone(),
        changes: vec![update.clone()],
        query_guard: Some(guard),
    };

    let other = connect().await;
    run(&*other, &format!("UPDATE {sql} SET note=N'DEFAULT NOTE'")).await;
    let report = provider
        .apply_row_changes(request, &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(
        report.results[0].outcome,
        ChangeOutcome::Conflict {
            expected: 1,
            actual: 0
        }
    );
    assert_eq!(
        scalar(&*session, &format!("SELECT note FROM {sql}")).await,
        Value::Text("DEFAULT NOTE".into())
    );

    let cancelled = RowChangeCancel::new();
    cancelled.cancel();
    let report = provider
        .apply_row_changes(
            RowChangeRequest {
                object: object.clone(),
                changes: vec![update.clone(); MAX_ROW_CHANGES_PER_BATCH + 1],
                query_guard: None,
            },
            &cancelled,
        )
        .await
        .unwrap();
    assert!(report.cancelled);
    assert_eq!(report.deferred, 1);
    assert_eq!(report.executed_changes, 0);
    assert_eq!(report.results, []);

    let incomplete = RowChange::Delete {
        key: RowKey::new(vec![key.values[1].clone()]),
        expected_rows_affected: 1,
    };
    let invalid = provider
        .apply_row_changes(
            RowChangeRequest {
                object: object.clone(),
                changes: vec![incomplete],
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::CONFIG_INVALID);

    let delete = RowChange::Delete {
        key,
        expected_rows_affected: 1,
    };
    let report = provider
        .apply_row_changes(
            RowChangeRequest {
                object,
                changes: vec![update, delete.clone(), delete],
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.rows_affected(), 2);
    assert_eq!(report.results[2].outcome, ChangeOutcome::RowNotFound);
    run(&*session, &format!("DROP TABLE {sql}")).await;
}

#[tokio::test]
#[ignore = "Proxy runs this in the disposable fixture with CREATE USER and IMPERSONATE permissions"]
async fn native_permissions_and_real_table_scope() {
    let session = connect().await;
    let (object, sql) = table(&*session).await;
    let provider = session.table_data().unwrap();
    let name = format!("d04_ro_{}", uuid::Uuid::new_v4().simple());
    let child = format!("[sqarvo_fixture].[{name}_child]");
    run(
        &*session,
        &format!(
            "CREATE TABLE {child} (tenant int NOT NULL, parent_id bigint NOT NULL,
             FOREIGN KEY (tenant, parent_id) REFERENCES {sql}(tenant, id) ON UPDATE NO ACTION);
         CREATE USER [{name}] WITHOUT LOGIN;
         GRANT SELECT ON OBJECT::{sql} TO [{name}];
         DENY INSERT, DELETE ON OBJECT::{sql} TO [{name}];
         DENY UPDATE ON OBJECT::{sql} (note) TO [{name}];
         INSERT INTO {sql} DEFAULT VALUES;
         EXECUTE AS USER=N'{name}'"
        ),
    )
    .await;
    let denied = provider
        .insert_rows(InsertRowsRequest::new(
            object.clone(),
            vec![InsertRow::new(vec![]); MAX_ROWS_PER_INSERT_BATCH + 1],
        ))
        .await
        .unwrap_err();
    assert_eq!(denied.category(), ErrorCategory::PermissionDenied);
    assert_eq!(denied.code(), ErrorCode::TABLE_DATA_PERMISSION_DENIED);
    for id in [2_147_483_650, -1] {
        let denied = provider
            .apply_row_changes(
                delete_request(&object, fixture_key(id)),
                &RowChangeCancel::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(denied.code(), ErrorCode::TABLE_DATA_PERMISSION_DENIED);
    }
    let proof = original_value_proof(&*session, &object, &sql, "note").await;
    let key = fixture_key(2_147_483_650);
    let guard = value_guard(
        proof,
        &key,
        column("note", Value::Text("stale value".into())),
    );
    let denied = provider
        .apply_row_changes(
            note_update(&object, key, Some(guard)),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::TABLE_DATA_PERMISSION_DENIED);
    assert_eq!(
        scalar(&*session, &format!("SELECT COUNT(*) FROM {sql}")).await,
        Value::Int(1)
    );
    run(&*session, &format!("REVERT; DROP USER [{name}]")).await;

    let mut wrong = object.clone();
    wrong.qualified_name.schema = Some("dbo".into());
    let error = provider
        .insert_rows(InsertRowsRequest::new(wrong, vec![InsertRow::new(vec![])]))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::METADATA_OBJECT_NOT_FOUND);
    let mut wrong_database = object.clone();
    wrong_database.qualified_name.catalog =
        Some(format!("missing_{}", uuid::Uuid::new_v4().simple()));
    let error = provider
        .insert_rows(InsertRowsRequest::new(
            wrong_database,
            vec![InsertRow::new(vec![])],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::NotFound);
    let mut wrong = object;
    wrong.kind = ObjectKind::View;
    let error = provider
        .insert_rows(InsertRowsRequest::new(wrong, vec![InsertRow::new(vec![])]))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    run(&*session, &format!("DROP TABLE {child}; DROP TABLE {sql}")).await;
}

#[tokio::test]
#[ignore = "Proxy runs this against an isolated ODBC 18 fixture with table DDL permission"]
async fn decimal_identity_roundtrips_as_exact_native_key() {
    let session = connect().await;
    let name = format!("d04_decimal_{}", uuid::Uuid::new_v4().simple());
    let sql = format!("[sqarvo_fixture].[{name}]");
    let object = table_ref(&*session, name).await;
    run(
        &*session,
        &format!("CREATE TABLE {sql} (id decimal(28,0) IDENTITY(100000000000000000000001,17) PRIMARY KEY)"),
    )
    .await;
    let provider = session.table_data().unwrap();
    let report = provider
        .insert_rows(InsertRowsRequest::new(
            object.clone(),
            vec![InsertRow::new(vec![])],
        ))
        .await
        .unwrap();
    let key = RowKey::new(vec![Value::Decimal(
        sqarvo_driver_api::Decimal::new("100000000000000000000001", 0).unwrap(),
    )]);
    assert_eq!(report.results[0].key.as_ref(), Some(&key));
    let deleted = provider
        .apply_row_changes(
            RowChangeRequest {
                object,
                changes: vec![RowChange::Delete {
                    key,
                    expected_rows_affected: 1,
                }],
                query_guard: None,
            },
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    run(&*session, &format!("DROP TABLE {sql}")).await;
}

#[tokio::test]
#[ignore = "Proxy runs this in the disposable fixture with CREATE USER and IMPERSONATE permissions"]
async fn masked_original_is_unverifiable_with_column_update_permission() {
    let session = connect().await;
    let other = connect().await;
    let (object, sql) = table(&*session).await;
    let user = format!("d04_mask_{}", uuid::Uuid::new_v4().simple());
    run(
        &*session,
        &format!(
            "ALTER TABLE {sql} ALTER COLUMN note ADD MASKED WITH (FUNCTION = 'default()');
             INSERT INTO {sql} DEFAULT VALUES;
             CREATE USER [{user}] WITHOUT LOGIN;
             GRANT SELECT ON OBJECT::{sql} TO [{user}];
             GRANT UPDATE ON OBJECT::{sql} (note) TO [{user}];
             EXECUTE AS USER=N'{user}'"
        ),
    )
    .await;
    let select = format!("SELECT note FROM {sql}");
    let masked = scalar(&*session, &select).await;
    assert_eq!(masked, Value::Text("xxxx".into()));
    let proof = original_value_proof(&*session, &object, &sql, "note").await;
    let key = fixture_key(2_147_483_650);
    let guard = value_guard(proof, &key, column("note", masked.clone()));

    run(
        &*other,
        &format!("UPDATE {sql} SET note=N'concurrent value'"),
    )
    .await;
    assert_eq!(scalar(&*session, &select).await, masked);
    let provider = session.table_data().unwrap();
    let error = provider
        .apply_row_changes(
            note_update(&object, key.clone(), Some(guard)),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    assert_eq!(
        scalar(&*other, &select).await,
        Value::Text("concurrent value".into())
    );

    let report = provider
        .apply_row_changes(note_update(&object, key, None), &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(report.rows_affected(), 1);
    assert_eq!(
        scalar(&*other, &select).await,
        Value::Text("updated".into())
    );
    run(
        &*session,
        &format!("REVERT; DROP USER [{user}]; DROP TABLE {sql}"),
    )
    .await;
}

#[tokio::test]
#[ignore = "Proxy runs this in the disposable fixture with trigger DDL and impersonation permissions"]
async fn hidden_cascade_keeps_outer_transaction_and_rows_intact() {
    let session = connect().await;
    let (object, parent) = table(&*session).await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let child = format!("[sqarvo_fixture].[child_{suffix}]");
    let marker = format!("[sqarvo_fixture].[marker_{suffix}]");
    let user = format!("d04_parent_{suffix}");
    run(
        &*session,
        &format!(
            "CREATE TABLE {child} (tenant int NOT NULL, parent_id bigint NOT NULL,
            FOREIGN KEY (tenant, parent_id) REFERENCES {parent}(tenant, id)
            ON DELETE CASCADE ON UPDATE CASCADE);
         CREATE TABLE {marker} (id int PRIMARY KEY);
         INSERT INTO {parent} DEFAULT VALUES;
         INSERT INTO {child} VALUES (41,2147483650)"
        ),
    )
    .await;
    run(
        &*session,
        &format!(
            "CREATE TRIGGER [sqarvo_fixture].[rollback_{suffix}] ON {child}
         AFTER UPDATE, DELETE AS BEGIN ROLLBACK TRANSACTION; END"
        ),
    )
    .await;
    run(
        &*session,
        &format!(
            "CREATE USER [{user}] WITHOUT LOGIN;
         GRANT SELECT, UPDATE, DELETE ON OBJECT::{parent} TO [{user}];
         GRANT SELECT, INSERT ON OBJECT::{marker} TO [{user}];
         EXECUTE AS USER=N'{user}'"
        ),
    )
    .await;

    // The new principal has no metadata permissions on the child.
    assert_eq!(
        scalar(&*session, &format!("SELECT OBJECT_ID(N'{child}', N'U')")).await,
        Value::Null
    );
    let tx = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Unspecified,
            read_only: false,
        })
        .await
        .unwrap();
    run(&*session, &format!("INSERT INTO {marker} VALUES (1)")).await;

    let key = fixture_key(2_147_483_650);
    let delete = delete_request(&object, key.clone());
    let update = RowChangeRequest {
        object,
        changes: vec![RowChange::Update {
            key,
            changes: vec![column("tenant", Value::Int(42))],
            expected_rows_affected: 1,
        }],
        query_guard: None,
    };
    let provider = session.table_data().unwrap();
    for request in [delete, update] {
        let error = provider
            .apply_row_changes(request, &RowChangeCancel::new())
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
        assert_eq!(
            scalar(&*session, "SELECT CONVERT(int,XACT_STATE())").await,
            Value::Int(1)
        );
    }
    session.commit_transaction(&tx).await.unwrap();
    run(&*session, &format!("REVERT; DROP USER [{user}]")).await;
    let observer = connect().await;
    for sql in [&parent, &child, &marker] {
        assert_eq!(
            scalar(&*observer, &format!("SELECT COUNT(*) FROM {sql}")).await,
            Value::Int(1)
        );
    }
    assert_eq!(
        scalar(&*observer, &format!("SELECT tenant FROM {child}")).await,
        Value::Int(41)
    );
    run(
        &*session,
        &format!("DROP TABLE {child}, {parent}, {marker}"),
    )
    .await;
}

#[tokio::test]
#[ignore = "Proxy runs this against an isolated ODBC 18 fixture with table DDL permission"]
async fn textsize_cannot_hide_a_changed_binary_original() {
    let session = connect().await;
    let other = connect().await;
    let (object, sql) = table(&*session).await;
    assert!(matches!(
        scalar(&*session, "SELECT @@TEXTSIZE").await,
        Value::Int(-1 | 2_147_483_647)
    ));
    run(
        &*session,
        &format!(
            "ALTER TABLE {sql} ADD payload varbinary(max) NULL;
             GO
                  INSERT INTO {sql} (payload) VALUES (0xAB01)"
        ),
    )
    .await;
    let select = format!("SELECT payload FROM {sql}");
    let proof = original_value_proof(&*session, &object, &sql, "payload").await;
    run(&*session, "SET TEXTSIZE 1").await;
    assert_eq!(scalar(&*session, "SELECT @@TEXTSIZE").await, Value::Int(1));
    let original = scalar(&*session, &select).await;
    assert_eq!(original, Value::Bytes(vec![0xAB]));

    run(&*other, &format!("UPDATE {sql} SET payload=0xAB02")).await;
    assert_eq!(scalar(&*session, &select).await, original);

    let key = fixture_key(2_147_483_650);
    let guard = value_guard(proof.clone(), &key, column("payload", original));
    let mut request = RowChangeRequest {
        object,
        changes: vec![RowChange::Update {
            key: key.clone(),
            changes: vec![column("payload", Value::Bytes(vec![0xAB, 0x03]))],
            expected_rows_affected: 1,
        }],
        query_guard: Some(guard),
    };
    let provider = session.table_data().unwrap();
    let error = provider
        .apply_row_changes(request.clone(), &RowChangeCancel::new())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    let concurrent = Value::Bytes(vec![0xAB, 0x02]);
    assert_eq!(scalar(&*other, &select).await, concurrent);

    run(&*session, "SET TEXTSIZE 2147483647").await;
    let report = provider
        .apply_row_changes(request.clone(), &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(
        report.results[0].outcome,
        ChangeOutcome::Conflict {
            expected: 1,
            actual: 0
        }
    );

    run(&*session, "SET TEXTSIZE -1").await;
    let original = scalar(&*session, &select).await;
    assert_eq!(original, concurrent);
    request.query_guard = Some(value_guard(proof, &key, column("payload", original)));
    let report = provider
        .apply_row_changes(request, &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(report.rows_affected(), 1);
    assert_eq!(
        scalar(&*other, &select).await,
        Value::Bytes(vec![0xAB, 0x03])
    );
    run(&*session, &format!("DROP TABLE {sql}")).await;
}
