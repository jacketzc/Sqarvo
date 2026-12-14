//! Guarded query-result edits against the disposable PostgreSQL TLS fixture.

use std::{collections::BTreeMap, time::Duration};

use sqarvo_common::{ErrorCode, QueryId, Result};
use sqarvo_driver_api::{
    BrowseOptions, ChangeOutcome, ColumnChange, ConnectionParams, Driver, DriverId, DriverSession,
    ExecuteRequest, ExecutionStart, InsertRow, InsertRowsRequest, IsolationLevel, PageRequest,
    QueryEditTarget, QueryWriteGuard, Row, RowChange, RowChangeCancel, RowChangeReport,
    RowChangeRequest, RowKey, Secret, TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_postgresql::PostgresqlDriver;
use uuid::Uuid;

async fn connect(database: &str) -> Box<dyn DriverSession> {
    connect_with_role(database, "d03_test", "D03_PG_TEST_PASSWORD").await
}

async fn connect_with_role(
    database: &str,
    role: &str,
    password_env: &str,
) -> Box<dyn DriverSession> {
    let port = std::env::var("D03_PG_TEST_PORT").unwrap().parse().unwrap();
    assert_ne!(port, 5432);
    let ca = std::fs::read_to_string(std::env::var("D03_PG_TEST_CA").unwrap()).unwrap();
    let password = Secret::new(std::env::var(password_env).unwrap());
    let params = ConnectionParams {
        driver_id: DriverId::new("postgresql").unwrap(),
        host: "127.0.0.1".to_owned(),
        port,
        database: Some(database.to_owned()),
        username: Some(role.to_owned()),
        credential_ref: None,
        tls: TlsMode::VerifyFull,
        tls_server_name: Some("localhost".to_owned()),
        properties: BTreeMap::from([("tls_ca_pem".to_owned(), ca)]),
    };
    PostgresqlDriver::new()
        .connect(&params, Some(&password))
        .await
        .unwrap()
}

async fn sql(session: &dyn DriverSession, sql: &str) -> ExecutionStart {
    execute(session, sql).await.unwrap()
}

async fn execute(session: &dyn DriverSession, sql: &str) -> Result<ExecutionStart> {
    session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .await
}

fn first(start: ExecutionStart) -> Row {
    let batch = start.first_batch.unwrap();
    assert!(!batch.has_more);
    batch.rows.into_iter().next().unwrap()
}

struct Fixture {
    session: Box<dyn DriverSession>,
    schema: String,
    table: String,
}

impl Fixture {
    async fn new() -> Self {
        Self::in_database("postgres").await
    }

    async fn in_database(database: &str) -> Self {
        let session = connect(database).await;
        let schema = format!("Qe_{}", Uuid::new_v4().simple());
        let table = format!(r#""{schema}"."Items""#);
        sql(&*session, &format!(r#"CREATE SCHEMA "{schema}""#)).await;
        sql(
            &*session,
            &format!(
                r#"CREATE TABLE {table} (
                    "Part" int NOT NULL, part int NOT NULL, note text, other int DEFAULT 5,
                    PRIMARY KEY (part, "Part") INCLUDE (other)
                )"#
            ),
        )
        .await;
        sql(
            &*session,
            &format!("INSERT INTO {table} VALUES (11, 22, 'before', 5)"),
        )
        .await;
        Self {
            session,
            schema,
            table,
        }
    }

    async fn close(&self) {
        sql(
            &*self.session,
            &format!(r#"DROP SCHEMA "{}" CASCADE"#, self.schema),
        )
        .await;
    }

    async fn select(&self, projection: &str) -> ExecutionStart {
        sql(
            &*self.session,
            &format!("SELECT {projection} FROM {}", self.table),
        )
        .await
    }
}

fn update(target: QueryEditTarget, row: Row, value: &str) -> RowChangeRequest {
    request(target, row, Some(value))
}

fn request(target: QueryEditTarget, row: Row, value: Option<&str>) -> RowChangeRequest {
    let originals = target
        .columns
        .iter()
        .zip(row)
        .map(|(column, cell)| ColumnChange {
            column: column.name.clone(),
            value: cell.value,
        })
        .collect::<Vec<_>>();
    let key = RowKey::new(vec![Value::Int(22), Value::Int(11)]);
    let change = value.map_or_else(
        || RowChange::Delete {
            key: key.clone(),
            expected_rows_affected: 1,
        },
        |value| RowChange::Update {
            key: key.clone(),
            changes: vec![ColumnChange {
                column: "note".to_owned(),
                value: Value::Text(value.to_owned()),
            }],
            expected_rows_affected: 1,
        },
    );
    RowChangeRequest {
        object: target.object.clone(),
        changes: vec![change],
        query_guard: Some(QueryWriteGuard {
            target,
            originals: vec![originals],
        }),
    }
}

async fn apply(session: &dyn DriverSession, request: RowChangeRequest) -> Result<RowChangeReport> {
    session
        .table_data()
        .unwrap()
        .apply_row_changes(request, &RowChangeCancel::new())
        .await
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_uses_native_origins_and_exact_names() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let projection = r#"PART AS "p", "Part" AS "P", note AS description"#;
    let start = fixture.select(projection).await;
    let proof = start.edit_target.clone().unwrap();
    let row = first(start);
    assert_eq!(proof.object.session_id, session.session_id());
    assert_eq!(
        proof.object.qualified_name.catalog.as_deref(),
        Some("postgres")
    );
    assert_eq!(
        proof.object.qualified_name.schema.as_deref(),
        Some(fixture.schema.as_str())
    );
    assert_eq!(proof.object.qualified_name.name, "Items");
    assert_eq!(proof.primary_key.column_names(), ["part", "Part"]);
    assert_eq!(
        proof
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["part", "Part", "note"]
    );
    assert!(!proof.can_delete);
    assert_eq!(row[0].value, Value::Int(22));
    assert_eq!(row[1].value, Value::Int(11));

    let request = update(proof.clone(), row.clone(), "edited");
    let mut wrong_database = request.clone();
    wrong_database.object.qualified_name.catalog = Some("d03_other".to_owned());
    assert!(apply(session, wrong_database).await.is_err());
    let other_database = connect("d03_other").await;
    assert!(apply(&*other_database, request.clone()).await.is_err());

    let mut wrong_case = request.clone();
    let RowChange::Update { changes, .. } = &mut wrong_case.changes[0] else {
        unreachable!()
    };
    changes[0].column = "NOTE".to_owned();
    assert!(apply(session, wrong_case).await.is_err());
    assert!(
        apply(session, request.clone()).await.unwrap().results[0]
            .outcome
            .is_applied()
    );
    assert_eq!(
        apply(session, request).await.unwrap().results[0].outcome,
        ChangeOutcome::Conflict {
            expected: 1,
            actual: 0
        }
    );
    assert!(
        apply(session, request_delete(proof.clone(), row))
            .await
            .is_err()
    );

    guarded_insert_and_delete(&fixture, proof).await;
    fixture.close().await;
}

async fn guarded_insert_and_delete(fixture: &Fixture, proof: QueryEditTarget) {
    let session = &*fixture.session;
    let provider = session.table_data().unwrap();
    let row = InsertRow {
        values: vec![
            ColumnChange {
                column: "Part".to_owned(),
                value: Value::Int(12),
            },
            ColumnChange {
                column: "part".to_owned(),
                value: Value::Int(23),
            },
            ColumnChange {
                column: "note".to_owned(),
                value: Value::Null,
            },
        ],
    };
    let insert = InsertRowsRequest {
        object: proof.object.clone(),
        rows: vec![row],
        query_guard: Some(QueryWriteGuard {
            target: proof,
            originals: Vec::new(),
        }),
    };
    let mut outside = insert.clone();
    outside.rows[0].values.push(ColumnChange {
        column: "other".to_owned(),
        value: Value::Int(9),
    });
    assert!(provider.insert_rows(outside).await.is_err());
    let report = provider.insert_rows(insert).await.unwrap();
    assert!(!report.rolled_back);
    assert!(report.results[0].outcome.is_inserted());
    assert_eq!(
        report.results[0].key.as_ref().unwrap().values,
        [Value::Int(23), Value::Int(12)]
    );

    let full = fixture.select("*").await;
    let proof = full.edit_target.unwrap();
    assert!(proof.can_delete);
    let first = full
        .first_batch
        .unwrap()
        .rows
        .into_iter()
        .find(|row| row[0].value == Value::Int(11))
        .unwrap();
    assert!(
        apply(session, request_delete(proof, first))
            .await
            .unwrap()
            .results[0]
            .outcome
            .is_applied()
    );
    assert_eq!(
        first_row_count(session, &fixture.table).await,
        Value::Int(1)
    );
}

fn request_delete(target: QueryEditTarget, row: Row) -> RowChangeRequest {
    request(target, row, None)
}

async fn first_row_count(session: &dyn DriverSession, table: &str) -> Value {
    first(sql(session, &format!("SELECT count(*) FROM {table}")).await)[0]
        .value
        .clone()
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_refuses_ambiguous_or_unproven_sources() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    for projection in [
        "part AS \"Part\", note",
        "part, \"Part\", note || '' AS note",
        "part, \"Part\", part",
        "part AS same, \"Part\" AS same",
        "tableoid, part, \"Part\"",
        "DISTINCT part, \"Part\", note",
    ] {
        assert!(
            fixture.select(projection).await.edit_target.is_none(),
            "{projection}"
        );
    }
    let empty = format!("SELECT * FROM {} WHERE false", fixture.table);
    assert!(sql(session, &empty).await.edit_target.is_none());
    sql(
        session,
        &format!(r#"SET search_path TO "{}""#, fixture.schema),
    )
    .await;
    assert_eq!(
        sql(session, r#"SELECT * FROM "Items""#)
            .await
            .edit_target
            .unwrap()
            .object
            .qualified_name
            .schema,
        Some(fixture.schema.clone())
    );

    // The SELECT below binds to the temporary shadow, even though its names
    // and projected types match the eligible permanent table.
    sql(
        session,
        &format!(
            r#"CREATE TEMP TABLE "Items" (LIKE {} INCLUDING ALL)"#,
            fixture.table
        ),
    )
    .await;
    sql(
        session,
        r#"INSERT INTO "Items" VALUES (11, 22, 'shadow', 5)"#,
    )
    .await;
    let shadow = sql(session, r#"SELECT * FROM "Items""#).await;
    assert!(shadow.edit_target.is_none());
    assert_eq!(first(shadow)[2].value, Value::Text("shadow".to_owned()));

    sql(
        session,
        &format!(
            r#"CREATE VIEW "{}".v AS SELECT * FROM {}"#,
            fixture.schema, fixture.table
        ),
    )
    .await;
    assert!(
        sql(session, &format!(r#"SELECT * FROM "{}".v"#, fixture.schema))
            .await
            .edit_target
            .is_none()
    );
    sql(
        session,
        &format!(
            r#"CREATE TABLE "{}".child () INHERITS ({})"#,
            fixture.schema, fixture.table
        ),
    )
    .await;
    assert!(fixture.select("*").await.edit_target.is_none());
    sql(
        session,
        &format!(
            r#"CREATE TABLE "{}".deferred (id int PRIMARY KEY DEFERRABLE)"#,
            fixture.schema
        ),
    )
    .await;
    sql(
        session,
        &format!(r#"INSERT INTO "{}".deferred VALUES (1)"#, fixture.schema),
    )
    .await;
    assert!(
        sql(
            session,
            &format!(r#"SELECT * FROM "{}".deferred"#, fixture.schema)
        )
        .await
        .edit_target
        .is_none()
    );

    fixture.close().await;
    assert_read_only_modes().await;
}

async fn assert_read_only_modes() {
    let fresh = Fixture::new().await;
    let read_session = &*fresh.session;
    let transaction = read_session
        .begin_transaction(TransactionOptions {
            read_only: true,
            isolation: IsolationLevel::ReadCommitted,
        })
        .await
        .unwrap();
    assert!(fresh.select("*").await.edit_target.is_none());
    read_session
        .rollback_transaction(&transaction)
        .await
        .unwrap();
    sql(read_session, "SET standard_conforming_strings = off").await;
    assert!(fresh.select("*").await.edit_target.is_none());
    fresh.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_rechecks_generation_and_locks_originals() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let writer = connect("postgres").await;
    let Value::Int(editor_pid) =
        first(sql(session, "SELECT pg_catalog.pg_backend_pid()").await)[0].value
    else {
        panic!("expected native backend PID");
    };
    let before = fixture.select("*").await;
    let proof = before.edit_target.clone().unwrap();
    let request = update(proof, first(before), "must not overwrite");
    let transaction = writer
        .begin_transaction(TransactionOptions {
            read_only: false,
            isolation: IsolationLevel::ReadCommitted,
        })
        .await
        .unwrap();
    sql(
        &*writer,
        &format!("UPDATE {} SET note = 'concurrent'", fixture.table),
    )
    .await;
    let check = connect("postgres").await;
    let mut compare = std::pin::pin!(apply(session, request));
    tokio::select! {
        outcome = &mut compare => panic!("guarded write settled before locking the row: {outcome:?}"),
        waited = tokio::time::timeout(Duration::from_secs(8), wait_for_lock(&*check, editor_pid, "FOR UPDATE")) => {
            waited.expect("guarded write should wait inside SELECT FOR UPDATE");
        }
    }
    writer.commit_transaction(&transaction).await.unwrap();
    let report = compare.await.unwrap();
    assert_eq!(
        report.results[0].outcome,
        ChangeOutcome::Conflict {
            expected: 1,
            actual: 0
        }
    );
    assert_eq!(
        first(fixture.select("*").await)[2].value,
        Value::Text("concurrent".to_owned())
    );

    for ddl in [
        format!("ALTER TABLE {} ADD COLUMN added int", fixture.table),
        format!("TRUNCATE TABLE {}", fixture.table),
        format!(r#"ALTER TABLE {} RENAME TO "OldItems""#, fixture.table),
    ] {
        let before = fixture.select(r#"part, "Part", note"#).await;
        let proof = before.edit_target.clone().unwrap();
        let stale = update(proof, first(before), "stale");
        sql(&*writer, &ddl).await;
        if ddl.starts_with("TRUNCATE") {
            sql(
                &*writer,
                &format!(
                    "INSERT INTO {} VALUES (11, 22, 'concurrent', 5)",
                    fixture.table
                ),
            )
            .await;
        }
        if ddl.contains("RENAME") {
            sql(
                &*writer,
                &format!(
                    r#"CREATE TABLE {} (LIKE "{}"."OldItems" INCLUDING ALL)"#,
                    fixture.table, fixture.schema
                ),
            )
            .await;
            sql(
                &*writer,
                &format!(
                    "INSERT INTO {} VALUES (11, 22, 'concurrent', 5)",
                    fixture.table
                ),
            )
            .await;
        }
        assert_eq!(
            apply(session, stale).await.unwrap_err().code(),
            ErrorCode::SCHEMA_STALE
        );
        assert_eq!(
            first(fixture.select("note").await)[0].value,
            Value::Text("concurrent".to_owned())
        );
    }
    fixture.close().await;
}

async fn wait_for_lock(observer: &dyn DriverSession, editor_pid: i64, statement: &str) {
    let blocked = format!(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_stat_activity
         WHERE pid = {editor_pid} AND wait_event_type = 'Lock' AND strpos(query, '{statement}') > 0)"
    );
    while first(sql(observer, &blocked).await)[0].value != Value::Bool(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_rejects_a_fixed_snapshot_after_concurrent_ddl() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let writer = connect("postgres").await;
    let original = fixture.select("*").await;
    let target = original.edit_target.clone().unwrap();
    let object = target.object.clone();
    let delete = request_delete(target, first(original));
    let mut browse_delete = delete.clone();
    browse_delete.query_guard = None;
    let data = session.table_data().unwrap();
    assert!(
        !data
            .browse(&object, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    let transaction = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::RepeatableRead,
            read_only: false,
        })
        .await
        .unwrap();

    // Establish the old catalog snapshot before DDL, without locking the target.
    let catalog_count = format!(
        "SELECT count(*) FROM pg_catalog.pg_attribute
         WHERE attrelid = '{}'::regclass AND attnum > 0 AND NOT attisdropped",
        fixture.table
    );
    assert_eq!(
        first(sql(session, &catalog_count).await)[0].value,
        Value::Int(4)
    );
    sql(
        &*writer,
        &format!(
            "ALTER TABLE {} ADD COLUMN fresh int DEFAULT 83",
            fixture.table
        ),
    )
    .await;
    let native = fixture.select("*").await;
    assert!(native.edit_target.is_none());
    assert_eq!(first(native)[4].value, Value::Int(83));
    assert_eq!(
        first(sql(session, &catalog_count).await)[0].value,
        Value::Int(4)
    );

    assert_eq!(
        apply(session, delete.clone()).await.unwrap_err().code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert!(
        data.browse(&object, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    assert_eq!(
        apply(session, browse_delete.clone())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert_eq!(
        first_row_count(session, &fixture.table).await,
        Value::Int(1)
    );
    session.commit_transaction(&transaction).await.unwrap();

    sql(
        session,
        "SET default_transaction_isolation TO 'repeatable read'",
    )
    .await;
    assert!(fixture.select("*").await.edit_target.is_none());
    assert_eq!(
        apply(session, delete).await.unwrap_err().code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert_eq!(
        apply(session, browse_delete).await.unwrap_err().code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    assert_eq!(
        first_row_count(&*writer, &fixture.table).await,
        Value::Int(1)
    );
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn browse_batch_refuses_trigger_that_changes_another_rows_identity() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let table = format!(r#""{}"."Rekey""#, fixture.schema);
    sql(
        session,
        &format!("CREATE TABLE {table} (id int PRIMARY KEY, marker text); INSERT INTO {table} VALUES (10, 'original A'), (20, 'original B')"),
    )
    .await;
    let object = sqarvo_driver_api::ObjectRef {
        session_id: session.session_id(),
        qualified_name: sqarvo_driver_api::QualifiedName::new(
            Some("postgres".to_owned()),
            Some(fixture.schema.clone()),
            "Rekey",
        ),
        kind: sqarvo_driver_api::ObjectKind::Table,
    };
    let data = session.table_data().unwrap();
    assert!(
        !data
            .browse(&object, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    let function = format!(r#""{}"."MoveNeighbor""#, fixture.schema);
    let writer = connect("postgres").await;
    sql(
        &*writer,
        &format!(
            "CREATE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN UPDATE {table} SET id = 30 WHERE id = 20; NEW.id = 20; RETURN NEW; END $$;
             CREATE TRIGGER move_neighbor BEFORE UPDATE OF marker ON {table}
               FOR EACH ROW EXECUTE FUNCTION {function}()",
        ),
    )
    .await;
    let request = RowChangeRequest {
        object: object.clone(),
        changes: vec![
            RowChange::Update {
                key: RowKey::new(vec![Value::Int(10)]),
                changes: vec![ColumnChange {
                    column: "marker".to_owned(),
                    value: Value::Text("attempted edit".to_owned()),
                }],
                expected_rows_affected: 1,
            },
            RowChange::Delete {
                key: RowKey::new(vec![Value::Int(20)]),
                expected_rows_affected: 1,
            },
        ],
        query_guard: None,
    };
    assert_eq!(
        apply(session, request).await.unwrap_err().code(),
        ErrorCode::TABLE_DATA_READ_ONLY
    );
    let page = data
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert!(page.read_only);
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[0][0].value, Value::Int(10));
    assert_eq!(page.rows[0][1].value, Value::Text("original A".to_owned()));
    assert_eq!(page.rows[1][0].value, Value::Int(20));
    assert_eq!(page.rows[1][1].value, Value::Text("original B".to_owned()));
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn system_catalog_is_read_only_for_a_native_admin() {
    let session = connect_with_role("postgres", "postgres", "D03_PG_TEST_ADMIN_PASSWORD").await;
    let role = first(
        sql(
            &*session,
            "SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user",
        )
        .await,
    );
    assert_eq!(role[0].value, Value::Bool(true));
    let object = sqarvo_driver_api::ObjectRef {
        session_id: session.session_id(),
        qualified_name: sqarvo_driver_api::QualifiedName::new(
            Some("postgres".to_owned()),
            Some("pg_catalog".to_owned()),
            "pg_am",
        ),
        kind: sqarvo_driver_api::ObjectKind::Table,
    };
    let data = session.table_data().unwrap();
    let page = data
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert!(!page.rows.is_empty() && page.read_only);
    let error = apply(
        &*session,
        RowChangeRequest {
            object,
            changes: vec![RowChange::Delete {
                key: RowKey::new(vec![Value::Int(0)]),
                expected_rows_affected: 1,
            }],
            query_guard: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn browse_batch_does_not_delete_an_update_with_a_missing_neighbors_key() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let table = format!(r#""{}"."Rekey""#, fixture.schema);
    sql(
        session,
        &format!("CREATE TABLE {table} (id int GENERATED ALWAYS AS (qty * 10) STORED PRIMARY KEY, qty int, marker text); INSERT INTO {table} (qty, marker) VALUES (1, 'A'), (2, 'B')"),
    ).await;
    let object = sqarvo_driver_api::ObjectRef {
        session_id: session.session_id(),
        qualified_name: sqarvo_driver_api::QualifiedName::new(
            Some("postgres".to_owned()),
            Some(fixture.schema.clone()),
            "Rekey",
        ),
        kind: sqarvo_driver_api::ObjectKind::Table,
    };
    let data = session.table_data().unwrap();
    let before = data
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert_eq!(before.rows.len(), 2);
    let writer = connect("postgres").await;
    sql(&*writer, &format!("DELETE FROM {table} WHERE id = 20")).await;
    let request = RowChangeRequest {
        object,
        changes: vec![
            RowChange::Update {
                key: RowKey::new(vec![Value::Int(10)]),
                changes: vec![ColumnChange {
                    column: "qty".to_owned(),
                    value: Value::Int(2),
                }],
                expected_rows_affected: 1,
            },
            RowChange::Delete {
                key: RowKey::new(vec![Value::Int(20)]),
                expected_rows_affected: 1,
            },
        ],
        query_guard: None,
    };
    for _ in 0..2 {
        let error = apply(session, request.clone()).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::TABLE_DATA_ROW_DELETED);
        let row = first(sql(&*writer, &format!("SELECT id, marker FROM {table}")).await);
        assert_eq!(row[0].value, Value::Int(10));
        assert_eq!(row[1].value, Value::Text("A".to_owned()));
    }
    let mut delete_neighbor = request.clone();
    delete_neighbor.changes.remove(0);
    sql(
        &*writer,
        &format!("INSERT INTO {table} (qty, marker) VALUES (2, 'replacement')"),
    )
    .await;
    let error = apply(session, delete_neighbor.clone()).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_ROW_DELETED);
    let replacement = first(
        sql(
            &*writer,
            &format!("SELECT marker FROM {table} WHERE id = 20"),
        )
        .await,
    );
    assert_eq!(replacement[0].value, Value::Text("replacement".to_owned()));
    sql(&*writer, &format!("DELETE FROM {table} WHERE id = 20")).await;
    let mut change_only_a = request;
    change_only_a.changes.pop();
    let (report, refreshed) = data
        .apply_browse_row_changes(change_only_a, &RowChangeCancel::new())
        .await
        .unwrap();
    assert_eq!(report.rows_affected(), 1);
    assert!(
        refreshed[0].is_none(),
        "the old and new row labels share the same key until refresh"
    );
    let error = apply(session, delete_neighbor).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_ROW_DELETED);
    let remaining = first(sql(&*writer, &format!("SELECT id, marker FROM {table}")).await);
    assert_eq!(remaining[0].value, Value::Int(20));
    assert_eq!(remaining[1].value, Value::Text("A".to_owned()));
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_rechecks_ddl_that_commits_while_the_pin_waits() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let writer = connect("postgres").await;
    let observer = connect("postgres").await;
    let Value::Int(pid) = first(sql(session, "SELECT pg_catalog.pg_backend_pid()").await)[0].value
    else {
        panic!("expected native backend PID");
    };
    let original = fixture.select("*").await;
    let target = original.edit_target.clone().unwrap();
    let transaction = writer
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    sql(
        &*writer,
        &format!(
            "ALTER TABLE {} ADD COLUMN fresh int DEFAULT 73",
            fixture.table
        ),
    )
    .await;
    let mut delete = std::pin::pin!(apply(session, request_delete(target, first(original))));
    tokio::select! {
        outcome = &mut delete => panic!("guarded delete settled before acquiring the native pin: {outcome:?}"),
        waited = tokio::time::timeout(Duration::from_secs(8), wait_for_target_relation_lock(&*observer, pid, &fixture.table)) => {
            waited.expect("write must wait on the target relation owned by ALTER TABLE");
        }
    }
    writer.commit_transaction(&transaction).await.unwrap();
    assert_eq!(delete.await.unwrap_err().code(), ErrorCode::SCHEMA_STALE);
    assert_eq!(
        first_row_count(session, &fixture.table).await,
        Value::Int(1)
    );
    assert_eq!(
        first(fixture.select("fresh").await)[0].value,
        Value::Int(73)
    );
    fixture.close().await;
}

async fn wait_for_target_relation_lock(observer: &dyn DriverSession, pid: i64, table: &str) {
    let query = format!(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks WHERE pid = {pid}
            AND locktype = 'relation' AND relation = '{table}'::pg_catalog.regclass
            AND NOT granted)"
    );
    while first(sql(observer, &query).await)[0].value != Value::Bool(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_checks_update_lock_and_delete_permissions() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    sql(
        session,
        &format!("REVOKE UPDATE ON {} FROM CURRENT_USER", fixture.table),
    )
    .await;
    let select = fixture.select("*").await;
    assert!(select.edit_target.is_none());
    assert_eq!(first(select)[2].value, Value::Text("before".to_owned()));

    sql(
        session,
        &format!("GRANT UPDATE (note) ON {} TO CURRENT_USER", fixture.table),
    )
    .await;
    let select = fixture.select("*").await;
    let target = select.edit_target.clone().unwrap();
    assert!(target.can_delete);
    let delete = request_delete(target, first(select));
    sql(
        session,
        &format!("GRANT UPDATE ON {} TO CURRENT_USER", fixture.table),
    )
    .await;
    sql(
        session,
        &format!("REVOKE DELETE ON {} FROM CURRENT_USER", fixture.table),
    )
    .await;

    let select = fixture.select("*").await;
    let target = select.edit_target.clone().unwrap();
    assert!(!target.can_delete);
    assert!(apply(session, delete.clone()).await.is_err());
    let report = apply(session, update(target, first(select), "editable"))
        .await
        .unwrap();
    assert!(report.results[0].outcome.is_applied());

    sql(
        session,
        &format!("GRANT DELETE ON {} TO CURRENT_USER", fixture.table),
    )
    .await;
    sql(
        session,
        &format!("REVOKE UPDATE ON {} FROM CURRENT_USER", fixture.table),
    )
    .await;
    sql(
        session,
        &format!("GRANT UPDATE (note) ON {} TO CURRENT_USER", fixture.table),
    )
    .await;
    let select = fixture.select("*").await;
    let target = select.edit_target.clone().unwrap();
    assert!(target.can_delete);
    let report = apply(session, request_delete(target, first(select)))
        .await
        .unwrap();
    assert!(report.results[0].outcome.is_applied());
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS database with SELECT revoked on pg_catalog.pg_inherits"]
async fn query_edit_catalog_probe_error_preserves_explicit_transaction() {
    let database = std::env::var("D03_PG_TEST_DENIED_CATALOG_DB").expect("disposable ACL database");
    assert!(database.starts_with("d03_qe_acl_"));
    let fixture = Fixture::in_database(&database).await;
    let session = &*fixture.session;
    let denied = execute(session, "SELECT * FROM pg_catalog.pg_inherits LIMIT 0").await;
    assert!(denied.is_err(), "fixture must deny the catalog read");
    let denied = execute(session, "SELECT * FROM pg_catalog.pg_trigger LIMIT 0").await;
    assert!(
        denied.is_err(),
        "fixture must deny the trigger catalog read"
    );

    let transaction = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    sql(
        session,
        &format!("UPDATE {} SET note = 'before probe'", fixture.table),
    )
    .await;
    let select = fixture.select("*").await;
    assert!(select.edit_target.is_none());
    assert_eq!(
        first(select)[2].value,
        Value::Text("before probe".to_owned())
    );
    let object = sqarvo_driver_api::ObjectRef {
        session_id: session.session_id(),
        qualified_name: sqarvo_driver_api::QualifiedName::new(
            Some(database),
            Some(fixture.schema.clone()),
            "Items",
        ),
        kind: sqarvo_driver_api::ObjectKind::Table,
    };
    let page = session
        .table_data()
        .unwrap()
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert!(page.read_only);
    assert_eq!(
        page.rows[0][2].value,
        Value::Text("before probe".to_owned())
    );
    sql(session, &format!("UPDATE {} SET other = 24", fixture.table)).await;
    session.commit_transaction(&transaction).await.unwrap();

    let row = first(fixture.select("*").await);
    assert_eq!(row[2].value, Value::Text("before probe".to_owned()));
    assert_eq!(row[3].value, Value::Int(24));
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable TLS PostgreSQL fixture"]
async fn query_edit_refuses_multi_table_reads_and_writes() {
    let fixture = Fixture::new().await;
    let session = &*fixture.session;
    let table = &fixture.table;
    let peer = format!(r#""{}".peer"#, fixture.schema);
    sql(
        session,
        &format!("CREATE TABLE {peer} (part int PRIMARY KEY, note text)"),
    )
    .await;
    sql(session, &format!("INSERT INTO {peer} VALUES (22, 'peer')")).await;
    for statement in [
        format!(r#"SELECT a.part, a."Part", a.note FROM {table} a JOIN {peer} b USING (part)"#),
        format!(
            r#"SELECT a.part, a."Part", a.note FROM {table} a, {peer} b WHERE a.part = b.part"#
        ),
        format!(
            r#"UPDATE {table} a SET note = b.note FROM {peer} b WHERE a.part = b.part RETURNING a.part, a."Part", a.note"#
        ),
        format!(
            r#"WITH changed AS (UPDATE {peer} SET note = 'cte' RETURNING part) SELECT a.part, a."Part", a.note FROM {table} a"#
        ),
    ] {
        let read = sql(session, &statement).await;
        assert!(read.edit_target.is_none(), "{statement}");
        assert_eq!(first(read)[0].value, Value::Int(22));
    }
    assert_eq!(
        first(fixture.select("note").await)[0].value,
        Value::Text("peer".to_owned())
    );
    assert_eq!(
        first(sql(session, &format!("SELECT note FROM {peer}")).await)[0].value,
        Value::Text("cte".to_owned())
    );
    fixture.close().await;
}
