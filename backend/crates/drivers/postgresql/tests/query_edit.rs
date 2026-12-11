//! Guarded query-result edits against the disposable PostgreSQL TLS fixture.

use std::{collections::BTreeMap, time::Duration};

use sqarvo_common::{ErrorCode, QueryId, Result};
use sqarvo_driver_api::{
    ChangeOutcome, ColumnChange, ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest,
    ExecutionStart, InsertRow, InsertRowsRequest, IsolationLevel, QueryEditTarget, QueryWriteGuard,
    Row, RowChange, RowChangeCancel, RowChangeReport, RowChangeRequest, RowKey, Secret, TlsMode,
    TransactionOptions, Value,
};
use sqarvo_driver_postgresql::PostgresqlDriver;
use uuid::Uuid;

async fn connect(database: &str) -> Box<dyn DriverSession> {
    let port = std::env::var("D03_PG_TEST_PORT").unwrap().parse().unwrap();
    assert_ne!(port, 5432);
    let ca = std::fs::read_to_string(std::env::var("D03_PG_TEST_CA").unwrap()).unwrap();
    let password = Secret::new(std::env::var("D03_PG_TEST_PASSWORD").unwrap());
    let params = ConnectionParams {
        driver_id: DriverId::new("postgresql").unwrap(),
        host: "127.0.0.1".to_owned(),
        port,
        database: Some(database.to_owned()),
        username: Some("d03_test".to_owned()),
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
    session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .await
        .unwrap()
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
        let session = connect("postgres").await;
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
        waited = tokio::time::timeout(Duration::from_secs(8), wait_for_original_lock(&*check, editor_pid)) => {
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

async fn wait_for_original_lock(observer: &dyn DriverSession, editor_pid: i64) {
    let blocked = format!(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_stat_activity
         WHERE pid = {editor_pid} AND wait_event_type = 'Lock' AND query LIKE '%FOR UPDATE')"
    );
    while first(sql(observer, &blocked).await)[0].value != Value::Bool(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
