//! S29 uses a dedicated MariaDB 11.8.6 instance and an independent native observer.

use std::collections::BTreeMap;

use mysql_async::{Conn, OptsBuilder, prelude::Queryable};
use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_driver_api::ddl::compiler::{Effect, check_inspection, compile};
use sqarvo_driver_api::ddl::{Action, Change, Column, ColumnType, Literal};
use sqarvo_driver_api::schema::{
    Availability, Outcome, RecoveryMarker, SchemaKind, SchemaTarget, Step, StepState,
};
use sqarvo_driver_api::{
    ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest, TlsMode,
};
use sqarvo_driver_mariadb::MariaDbDriver;

const CATALOG: &str = "s29_schema_driver";
const WRITER: &str = "s29_schema_writer";
const INDEX_WRITER: &str = "s29_index_writer";

fn fixture_port() -> Option<u16> {
    let Ok(port) = std::env::var("SQARVO_S29_MARIADB_PORT") else {
        eprintln!("SKIP: set SQARVO_S29_MARIADB_PORT for the disposable S29 fixture");
        return None;
    };
    Some(port.parse().expect("fixture loopback port"))
}

async fn fixture(port: u16) -> (Conn, Box<dyn DriverSession>) {
    let mut observer = Conn::new(
        OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("root")),
    )
    .await
    .expect("connect to the disposable S29 fixture");
    for sql in [
        "CREATE DATABASE IF NOT EXISTS s29_schema_driver",
        "CREATE USER IF NOT EXISTS 's29_schema_writer'@'127.0.0.1'",
        "GRANT SELECT, SHOW VIEW, TRIGGER, EVENT, PROCESS ON *.* TO 's29_schema_writer'@'127.0.0.1'",
        "GRANT LOCK TABLES ON mysql.* TO 's29_schema_writer'@'127.0.0.1'",
        "GRANT CREATE, INSERT, ALTER, INDEX, DROP, LOCK TABLES ON s29_schema_driver.*
           TO 's29_schema_writer'@'127.0.0.1'",
        "CREATE USER IF NOT EXISTS 's29_index_writer'@'127.0.0.1'",
        "GRANT PROCESS ON *.* TO 's29_index_writer'@'127.0.0.1'",
        "GRANT SELECT, INDEX, ALTER, LOCK TABLES ON s29_schema_driver.*
           TO 's29_index_writer'@'127.0.0.1'",
        "USE s29_schema_driver",
        "DROP VIEW IF EXISTS foreign_dependency",
        "DROP TABLE IF EXISTS dependent, changed, initial_shape, second_target",
        "CREATE TABLE initial_shape (id INT PRIMARY KEY, payload VARCHAR(32)) ENGINE=InnoDB",
        "INSERT INTO initial_shape VALUES (1, 'stay'), (2, 'stay')",
        "CREATE TABLE second_target (id INT PRIMARY KEY, payload VARCHAR(32)) ENGINE=InnoDB",
        "INSERT INTO second_target VALUES (1, 'duplicate'), (2, 'duplicate')",
    ] {
        observer.query_drop(sql).await.unwrap();
    }
    (observer, connect(port, WRITER).await)
}

async fn connect(port: u16, account: &str) -> Box<dyn DriverSession> {
    MariaDbDriver::new()
        .connect(
            &ConnectionParams {
                driver_id: DriverId::new("mariadb").unwrap(),
                host: "127.0.0.1".into(),
                port,
                database: Some(CATALOG.into()),
                username: Some(account.into()),
                credential_ref: None,
                tls: TlsMode::Disabled,
                tls_server_name: None,
                properties: BTreeMap::new(),
            },
            None,
        )
        .await
        .expect("connect the writer with the required native grants")
}

fn add(name: &str) -> Action {
    Action::AddColumn {
        column: Column {
            name: name.into(),
            kind: ColumnType::Integer,
            nullable: false,
            default: Some(Literal::Integer(7)),
            identity: false,
        },
    }
}

fn index(unique: bool) -> Action {
    Action::CreateIndex {
        index: "by_payload".into(),
        columns: vec!["payload".into()],
        unique,
    }
}

fn target(table: &str) -> SchemaTarget {
    SchemaTarget {
        catalog: CATALOG.into(),
        schema: None,
        kind: SchemaKind::Table,
        name: table.into(),
    }
}

async fn plan(writer: &dyn DriverSession, table: &str, action: Action) -> Step {
    let target = target(table);
    let observed = writer.schema_snapshot(target.clone()).await.unwrap();
    assert_eq!(
        observed.actions[action.operation()],
        Availability::Available,
        "action {}, coverage {:?}, dependencies {:?}",
        action.operation(),
        observed.coverage,
        observed.dependencies
    );
    let change = Change {
        database: CATALOG.into(),
        table: table.into(),
        action,
    };
    let inspection = writer.schema_inspect(change.clone()).await.unwrap();
    let syntax = writer.ddl_syntax().unwrap();
    assert_eq!(
        check_inspection(&change, &inspection.metadata, &syntax).unwrap(),
        Effect::Apply
    );
    Step {
        target,
        guard: observed.guard().unwrap(),
        policy: inspection.policy,
        sql: compile(&change, &syntax)
            .unwrap_or_else(|error| panic!("{}: {error}", change.action.operation()))
            .sql,
        change,
    }
}

async fn apply(writer: &dyn DriverSession, step: Step, marker: &RecoveryMarker) {
    let result = writer
        .schema_apply(vec![step], marker.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded, "{result:?}");
    assert_eq!(result.steps[0].state, StepState::Confirmed);
}

async fn names(observer: &mut Conn, table: &str) -> Vec<String> {
    observer.exec(
        "SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
          ORDER BY ORDINAL_POSITION",
        (CATALOG, table),
    ).await.unwrap()
}

async fn verify_native_structure(
    observer: &mut Conn,
    writer: &dyn DriverSession,
    marker: &RecoveryMarker,
) {
    let table = "initial_shape";
    let step = plan(writer, table, add("extra")).await;
    assert_eq!(names(observer, table).await, ["id", "payload"]);
    apply(writer, step, marker).await;
    assert_eq!(names(observer, table).await, ["id", "payload", "extra"]);
    let rows: Vec<(i32, String, i32)> = observer
        .query("SELECT id, payload, extra FROM initial_shape ORDER BY id")
        .await
        .unwrap();
    assert_eq!(rows, [(1, "stay".into(), 7), (2, "stay".into(), 7)]);

    apply(writer, plan(writer, table, index(false)).await, marker).await;
    let found: Option<String> = observer
        .query_first(
            "SELECT COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE()
          AND TABLE_NAME = 'initial_shape' AND INDEX_NAME = 'by_payload'",
        )
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some("payload"));
    let drop_index = Action::DropIndex {
        index: "by_payload".into(),
    };
    apply(writer, plan(writer, table, drop_index).await, marker).await;
    let found: Option<String> = observer
        .query_first(
            "SELECT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE()
          AND TABLE_NAME = 'initial_shape' AND INDEX_NAME = 'by_payload'",
        )
        .await
        .unwrap();
    assert_eq!(found, None);

    let rename_column = Action::RenameColumn {
        column_name: "extra".into(),
        new_name: "renamed".into(),
    };
    apply(writer, plan(writer, table, rename_column).await, marker).await;
    assert_eq!(names(observer, table).await, ["id", "payload", "renamed"]);
    let drop_column = Action::DropColumn {
        column_name: "renamed".into(),
    };
    apply(writer, plan(writer, table, drop_column).await, marker).await;
    assert_eq!(names(observer, table).await, ["id", "payload"]);
    let rename = plan(
        writer,
        table,
        Action::RenameTable {
            new_table: "changed".into(),
        },
    )
    .await;
    let original = rename.guard.object_identity.clone();
    assert!(original.is_some());
    apply(writer, rename, marker).await;
    assert_eq!(names(observer, table).await, Vec::<String>::new());
    let renamed = writer.schema_snapshot(target("changed")).await.unwrap();
    assert_eq!(renamed.object_identity, original);
    let rows: Vec<(i32, String)> = observer
        .query("SELECT id, payload FROM changed ORDER BY id")
        .await
        .unwrap();
    assert_eq!(rows, [(1, "stay".into()), (2, "stay".into())]);
}

async fn verify_contention(
    observer: &mut Conn,
    writer: &dyn DriverSession,
    marker: &RecoveryMarker,
) {
    writer
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: "SET SESSION lock_wait_timeout=1".into(),
            max_rows: None,
            timeout: None,
        })
        .await
        .unwrap();
    let step = plan(writer, "changed", add("waits_for_transaction")).await;
    observer.query_drop("START TRANSACTION").await.unwrap();
    let payload: Option<String> = observer
        .query_first("SELECT payload FROM changed WHERE id=9")
        .await
        .unwrap();
    assert_eq!(payload.as_deref(), Some("replacement"));
    let blocked = writer
        .schema_apply(vec![step], marker.clone())
        .await
        .unwrap();
    assert_eq!(blocked.outcome, Outcome::Failed);
    assert_eq!(blocked.steps[0].state, StepState::NotRun);
    observer.query_drop("ROLLBACK").await.unwrap();
    assert_eq!(names(observer, "changed").await, ["id", "payload"]);
}

async fn verify_safety(observer: &mut Conn, writer: &dyn DriverSession, marker: &RecoveryMarker) {
    let guarded = plan(writer, "changed", add("will_not_apply")).await;
    observer
        .query_drop("CREATE TABLE dependent (id INT PRIMARY KEY REFERENCES changed(id))")
        .await
        .unwrap();
    let inbound = writer.schema_snapshot(target("changed")).await.unwrap();
    assert!(
        inbound
            .dependencies
            .iter()
            .any(|dependency| dependency.kind == "referencing_table")
    );
    observer.query_drop("DROP TABLE dependent").await.unwrap();
    observer
        .query_drop("CREATE VIEW foreign_dependency AS SELECT id FROM changed")
        .await
        .unwrap();
    let stale = writer
        .schema_apply(vec![guarded], marker.clone())
        .await
        .unwrap();
    assert_eq!(stale.steps[0].state, StepState::NotRun);
    assert_eq!(
        stale.steps[0].error.as_deref(),
        Some(ErrorCode::SCHEMA_BLOCKED.as_str())
    );
    observer
        .query_drop("DROP VIEW foreign_dependency")
        .await
        .unwrap();

    let plan_before_revoke = plan(writer, "changed", add("will_not_apply")).await;
    observer
        .query_drop("REVOKE ALTER ON s29_schema_driver.* FROM 's29_schema_writer'@'127.0.0.1'")
        .await
        .unwrap();
    let denied = writer.schema_snapshot(target("changed")).await.unwrap();
    assert_eq!(denied.actions["add_column"], Availability::PermissionDenied);
    let denied = writer
        .schema_apply(vec![plan_before_revoke], marker.clone())
        .await
        .unwrap();
    assert_eq!(denied.steps[0].state, StepState::NotRun);
    assert_eq!(
        denied.steps[0].error.as_deref(),
        Some(ErrorCode::METADATA_PERMISSION_DENIED.as_str())
    );
    observer
        .query_drop("GRANT ALTER ON s29_schema_driver.* TO 's29_schema_writer'@'127.0.0.1'")
        .await
        .unwrap();

    let drop = plan(writer, "changed", Action::DropTable { if_exists: false }).await;
    observer
        .query_drop("RENAME TABLE changed TO initial_shape")
        .await
        .unwrap();
    observer
        .query_drop("CREATE TABLE changed LIKE initial_shape")
        .await
        .unwrap();
    observer
        .query_drop("INSERT INTO changed VALUES (9, 'replacement')")
        .await
        .unwrap();
    let stale = writer
        .schema_apply(vec![drop], marker.clone())
        .await
        .unwrap();
    assert_eq!(stale.steps[0].state, StepState::NotRun);
    assert_eq!(
        stale.steps[0].error.as_deref(),
        Some(ErrorCode::SCHEMA_STALE.as_str())
    );
    assert_eq!(names(observer, "changed").await, ["id", "payload"]);
    let survivor: Option<String> = observer
        .query_first("SELECT payload FROM changed WHERE id=9")
        .await
        .unwrap();
    assert_eq!(survivor.as_deref(), Some("replacement"));
}

async fn verify_implicit_settlement(
    observer: &mut Conn,
    writer: &dyn DriverSession,
    marker: &RecoveryMarker,
) {
    let first = plan(writer, "initial_shape", add("confirmed_before_failure")).await;
    let second = plan(writer, "second_target", index(true)).await;
    let partial = writer
        .schema_apply(vec![first, second], marker.clone())
        .await
        .unwrap();
    assert_eq!(partial.outcome, Outcome::Partial, "{partial:?}");
    assert_eq!(partial.steps[0].state, StepState::Confirmed);
    assert_eq!(partial.steps[1].state, StepState::Rejected);
    assert_eq!(
        names(observer, "initial_shape").await,
        ["id", "payload", "confirmed_before_failure"]
    );
    let rows: Option<u64> = observer
        .query_first("SELECT COUNT(*) FROM second_target WHERE payload='duplicate'")
        .await
        .unwrap();
    assert_eq!(rows, Some(2));
    let found: Option<String> = observer
        .query_first(
            "SELECT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE()
          AND TABLE_NAME = 'second_target' AND INDEX_NAME = 'by_payload'",
        )
        .await
        .unwrap();
    assert_eq!(found, None);
}

#[tokio::test]
async fn same_actor_schema_ddl_respects_identity_permissions_and_real_effects() {
    let Some(port) = fixture_port() else { return };
    let (mut observer, writer) = fixture(port).await;
    let index_writer = connect(port, INDEX_WRITER).await;
    let actions = index_writer
        .schema_snapshot(target("second_target"))
        .await
        .unwrap()
        .actions;
    assert_eq!(actions["create_index"], Availability::Available);
    assert_eq!(actions["add_column"], Availability::Unknown);
    assert_eq!(actions["drop_table"], Availability::PermissionDenied);
    let index_step = Action::CreateIndex {
        index: "least_privilege".into(),
        columns: vec!["id".into()],
        unique: false,
    };
    apply(
        &*index_writer,
        plan(&*index_writer, "second_target", index_step).await,
        &index_writer.schema_recovery_marker().await.unwrap(),
    )
    .await;
    index_writer.close().await.unwrap();
    let marker = writer.schema_recovery_marker().await.unwrap();
    verify_native_structure(&mut observer, &*writer, &marker).await;
    verify_safety(&mut observer, &*writer, &marker).await;
    verify_contention(&mut observer, &*writer, &marker).await;
    verify_implicit_settlement(&mut observer, &*writer, &marker).await;

    let drop = plan(&*writer, "changed", Action::DropTable { if_exists: false }).await;
    apply(&*writer, drop, &marker).await;
    assert_eq!(names(&mut observer, "changed").await, Vec::<String>::new());

    // Prove cleanup left the normal actor usable after explicit lock and DDL.
    writer
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: "SELECT 1".into(),
            max_rows: Some(1),
            timeout: None,
        })
        .await
        .unwrap();
    writer.close().await.unwrap();
    observer
        .query_drop("DROP TABLE initial_shape, second_target")
        .await
        .unwrap();
    observer.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires the MariaDB DDL acknowledgment proxy"]
async fn lost_existing_table_ddl_acknowledgment_reports_unknown() {
    let port = fixture_port().expect("set the disposable S29 fixture port");
    let proxy_port = std::env::var("SQARVO_S29_MARIADB_PROXY_PORT")
        .expect("set the S29 proxy port")
        .parse()
        .expect("proxy loopback port");
    let (mut observer, recovery) = fixture(port).await;
    observer
        .query_drop("DROP TABLE IF EXISTS initial_shape, second_target, s29_alter_ack_unknown")
        .await
        .unwrap();
    observer
        .query_drop("CREATE TABLE s29_alter_ack_unknown (id INT PRIMARY KEY) ENGINE=InnoDB")
        .await
        .unwrap();
    observer
        .query_drop("INSERT INTO s29_alter_ack_unknown VALUES (21)")
        .await
        .unwrap();
    let writer = connect(proxy_port, WRITER).await;
    let marker = writer.schema_recovery_marker().await.unwrap();
    assert!(
        !recovery
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
    );
    let step = plan(&*writer, "s29_alter_ack_unknown", add("ack_unavailable")).await;
    let result = writer
        .schema_apply(vec![step.clone()], marker.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Unknown, "{result:?}");
    assert_eq!(result.steps[0].state, StepState::Unconfirmed);
    let row: Option<(i32, i32)> = observer
        .query_first("SELECT id, ack_unavailable FROM s29_alter_ack_unknown")
        .await
        .unwrap();
    assert_eq!(row, Some((21, 7)));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !recovery
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let replay = recovery.schema_apply(vec![step], marker).await.unwrap_err();
    assert_eq!(replay.code(), ErrorCode::SCHEMA_STALE);
    recovery.close().await.unwrap();
    observer
        .query_drop("DROP TABLE s29_alter_ack_unknown")
        .await
        .unwrap();
    observer.disconnect().await.unwrap();
}
