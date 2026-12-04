//! S26 tests for a disposable MariaDB 11.8.6 instance on the local loopback.

use std::collections::BTreeMap;

use sqarvo_common::{ErrorCategory, ErrorCode, QueryId};
use sqarvo_driver_api::ddl::compiler::compile;
use sqarvo_driver_api::ddl::{Action, Change, Column, ColumnType, Literal};
use sqarvo_driver_api::schema::{
    Atomicity, Availability, ConcurrencyProtection, DefaultValue, ExecutionPolicy, Outcome,
    SchemaKind, SchemaTarget, Snapshot, Step, StepState,
};
use sqarvo_driver_api::{
    ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest, TlsMode, Value,
};
use sqarvo_driver_mariadb::MariaDbDriver;
use sqarvo_driver_testkit::schema_policy_is_enforced;

const DATABASE: &str = "s26_schema_driver";
const OWNER: &str = "s26_schema_fixture";
const READER: &str = "s26_schema_limited";

fn fixture_port() -> Option<u16> {
    let Ok(port) = std::env::var("SQARVO_S26_MARIADB_PORT") else {
        eprintln!("SKIP: set SQARVO_S26_MARIADB_PORT for the disposable S26 fixture");
        return None;
    };
    Some(port.parse().expect("fixture loopback port"))
}

async fn session(port: u16, user: &str) -> Box<dyn DriverSession> {
    MariaDbDriver::new()
        .connect(
            &ConnectionParams {
                driver_id: DriverId::new("mariadb").unwrap(),
                host: "127.0.0.1".into(),
                port,
                database: Some(DATABASE.into()),
                username: Some(user.into()),
                credential_ref: None,
                tls: TlsMode::Disabled,
                tls_server_name: None,
                properties: BTreeMap::new(),
            },
            None,
        )
        .await
        .expect("connect to the disposable S26 fixture")
}

async fn sql(session: &dyn DriverSession, statement: &str) {
    session.execute(request(statement)).await.unwrap();
}

fn request(sql: &str) -> ExecuteRequest {
    ExecuteRequest {
        query_id: QueryId::new(),
        sql: sql.into(),
        max_rows: Some(16),
        timeout: None,
    }
}

fn table(name: &str) -> SchemaTarget {
    SchemaTarget {
        catalog: DATABASE.into(),
        schema: None,
        name: name.into(),
        kind: SchemaKind::Table,
    }
}

fn create(name: &str, columns: Vec<Column>) -> Change {
    Change {
        database: DATABASE.into(),
        table: name.into(),
        action: Action::CreateTable {
            columns,
            primary_key: Vec::new(),
            unique_constraints: Vec::new(),
            if_not_exists: false,
        },
    }
}

fn column(name: &str, kind: ColumnType, default: Option<Literal>) -> Column {
    Column {
        name: name.into(),
        kind,
        nullable: true,
        default,
        identity: false,
    }
}

async fn step(session: &dyn DriverSession, change: Change) -> Step {
    let target = table(&change.table);
    let before = session.schema_snapshot(target.clone()).await.unwrap();
    assert!(!before.exists);
    assert_eq!(before.actions["create_table"], Availability::Available);
    let inspection = session.schema_inspect(change.clone()).await.unwrap();
    assert!(inspection.metadata.native_additive);
    assert!(!inspection.metadata.dependencies_known);
    assert!(!inspection.metadata.destination_exists);
    let syntax = session.ddl_syntax().unwrap();
    let sql = compile(&change, &syntax).unwrap().sql;
    assert!(
        !session
            .schema_snapshot(target.clone())
            .await
            .unwrap()
            .exists
    );
    Step {
        target,
        guard: before.guard().unwrap(),
        policy: inspection.policy,
        change,
        sql,
    }
}

fn assert_native_properties(before: &Snapshot) {
    assert_eq!(before.primary_key, ["id", "required_text"]);
    assert_eq!(before.options["engine"], "InnoDB");
    assert_eq!(before.options["character_set"], "utf8mb4");
    assert_eq!(before.options["collation"], "utf8mb4_uca1400_ai_ci");
    assert_eq!(before.options["comment"], "literal AUTO_INCREMENT=42");
    assert_eq!(before.columns[0].declared_type, "bigint(20) unsigned");
    assert_eq!(before.columns[2].default, DefaultValue::Absent);
    assert_eq!(
        before.columns[3].default,
        DefaultValue::Constant("'NULL'".into())
    );
    assert_eq!(before.columns[3].properties["collation"], "utf8mb4_bin");
    assert_eq!(before.columns[4].default, DefaultValue::Null);
    assert_eq!(before.columns[5].properties["is_generated"], "ALWAYS");
    assert!(before.columns[5].properties["generation_expression"].contains("char_length"));
    assert_eq!(
        before.columns[6].default,
        DefaultValue::Constant("4.25".into())
    );
    assert_eq!(before.columns[7].properties["datetime_precision"], "3");
    assert!(matches!(
        &before.columns[7].default,
        DefaultValue::Expression(_)
    ));
    let prefix = before
        .indexes
        .iter()
        .find(|index| index.name == "short_desc")
        .unwrap();
    assert_eq!(prefix.parts[0].properties["prefix_length"], "3");
    assert_eq!(prefix.parts[0].properties["order"], "D");
    let fk = before
        .constraints
        .iter()
        .find(|constraint| constraint.name.as_deref() == Some("fk_native"))
        .unwrap();
    assert_eq!(fk.referenced_columns, [Some("parent_id".into())]);
    assert_eq!(fk.properties["on_delete"], "SET NULL");
    assert_eq!(fk.properties["on_update"], "CASCADE");
    let check = before
        .constraints
        .iter()
        .find(|constraint| constraint.kind == "CHECK")
        .unwrap();
    assert!(check.properties["expression"].contains("char_length"));
    assert_eq!(before.dependencies[0].name, "snapshot_trigger");
    assert!(
        before.dependencies[0]
            .native_definition
            .as_ref()
            .unwrap()
            .contains("BEFORE INSERT")
    );
    assert_eq!(before.actions["add_column"], Availability::Unknown);
}

async fn assert_suppressed_options_are_unknown(session: &dyn DriverSession, target: SchemaTarget) {
    sql(
        session,
        "SET SESSION sql_mode=CONCAT(@@sql_mode,',NO_FIELD_OPTIONS')",
    )
    .await;
    let limited_native = session.schema_snapshot(target).await.unwrap();
    assert_eq!(
        limited_native.coverage["native_definition"],
        Availability::Unknown
    );
    assert_eq!(
        limited_native.columns[5].properties["is_generated"],
        "ALWAYS"
    );
    sql(session, "SET SESSION sql_mode=DEFAULT").await;
}

#[tokio::test]
async fn snapshot_preserves_native_properties_without_fingerprinting_row_statistics() {
    let Some(port) = fixture_port() else { return };
    let a = session(port, OWNER).await;
    let b = session(port, OWNER).await;
    sql(&*a, "DROP VIEW IF EXISTS snapshot_view").await;
    sql(
        &*a,
        "DROP TABLE IF EXISTS snapshot_features, snapshot_parent",
    )
    .await;
    sql(
        &*a,
        "CREATE TABLE snapshot_parent (parent_id INT PRIMARY KEY)",
    )
    .await;
    sql(
        &*a,
        "CREATE TABLE snapshot_features (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
            parent INT,
            required_text VARCHAR(20) NOT NULL,
            optional_text VARCHAR(20) COLLATE utf8mb4_bin DEFAULT 'NULL',
            explicit_null INT DEFAULT NULL,
            calc INT AS (CHAR_LENGTH(required_text)) VIRTUAL,
            cost DECIMAL(8,2) DEFAULT 4.25,
            recorded TIMESTAMP(3) DEFAULT CURRENT_TIMESTAMP(3),
            `raw
) ENGINE=InnoDB AUTO_INCREMENT=867 is a name` INT,
            PRIMARY KEY (id, required_text),
            KEY short_desc (optional_text(3) DESC),
            UNIQUE KEY separate_unique (parent, required_text),
            CONSTRAINT check_size CHECK (CHAR_LENGTH(required_text) <= 20),
            CONSTRAINT fk_native FOREIGN KEY (parent) REFERENCES snapshot_parent(parent_id)
                ON DELETE SET NULL ON UPDATE CASCADE
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci
          COMMENT='literal AUTO_INCREMENT=42'",
    )
    .await;
    sql(&*a, "CREATE TRIGGER snapshot_trigger BEFORE INSERT ON snapshot_features FOR EACH ROW SET NEW.cost=COALESCE(NEW.cost,4.25)").await;
    sql(
        &*a,
        "CREATE VIEW snapshot_view AS SELECT id, required_text FROM snapshot_features",
    )
    .await;

    let target = table("snapshot_features");
    let before = a.schema_snapshot(target.clone()).await.unwrap();
    assert_native_properties(&before);
    assert_suppressed_options_are_unknown(&*a, target.clone()).await;

    sql(
        &*b,
        "INSERT INTO snapshot_features(required_text) VALUES ('new row')",
    )
    .await;
    let after = a.schema_snapshot(target.clone()).await.unwrap();
    assert_ne!(before.native_definition, after.native_definition);
    assert_eq!(before.guard().unwrap(), after.guard().unwrap());
    sql(&*b, "ANALYZE TABLE snapshot_features").await;
    let analyzed = a.schema_snapshot(target.clone()).await.unwrap();
    assert_eq!(before.guard().unwrap(), analyzed.guard().unwrap());
    sql(
        &*b,
        "ALTER TABLE snapshot_features ADD COLUMN external_revision INT",
    )
    .await;
    let changed = a.schema_snapshot(target.clone()).await.unwrap();
    assert_ne!(
        before.guard().unwrap().fingerprint,
        changed.guard().unwrap().fingerprint
    );

    let view = a
        .schema_snapshot(SchemaTarget {
            kind: SchemaKind::View,
            ..table("snapshot_view")
        })
        .await
        .unwrap();
    assert!(view.native_definition.unwrap().contains("VIEW"));
    assert_eq!(view.columns.len(), 2);
    assert_eq!(view.coverage["indexes"], Availability::Unsupported);
    let kind_mismatch = a.schema_snapshot(table("snapshot_view")).await.unwrap_err();
    assert_eq!(kind_mismatch.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
    sql(&*a, "CREATE TEMPORARY TABLE snapshot_features (shadow INT)").await;
    assert_eq!(
        a.schema_snapshot(target).await.unwrap_err().code(),
        ErrorCode::CAPABILITY_UNSUPPORTED
    );
    sql(&*a, "DROP TEMPORARY TABLE snapshot_features").await;
    sql(&*a, "DROP VIEW snapshot_view").await;
    sql(&*a, "DROP TABLE snapshot_features, snapshot_parent").await;
    a.close().await.unwrap();
    b.close().await.unwrap();
}

#[tokio::test]
async fn strict_create_receipts_report_partial_and_external_name_race() {
    let Some(port) = fixture_port() else { return };
    let a = session(port, OWNER).await;
    let b = session(port, OWNER).await;
    let reader = session(port, READER).await;
    sql(&*a, "DROP TABLE IF EXISTS s26_first, s26_second, s26_raced").await;

    let first = step(
        &*a,
        create("s26_first", vec![column("a", ColumnType::Integer, None)]),
    )
    .await;
    let too_wide = (0..24)
        .map(|i| column(&format!("long_{i}"), ColumnType::Varchar(4096), None))
        .collect();
    let second = step(&*a, create("s26_second", too_wide)).await;
    let marker = a.schema_recovery_marker().await.unwrap();
    assert!(!b.schema_recovery_stopped(marker.clone()).await.unwrap());
    assert!(
        !reader
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
    );
    let execution = a
        .schema_apply(vec![first, second], marker.clone())
        .await
        .unwrap();
    assert_eq!(execution.outcome, Outcome::Partial);
    assert_eq!(execution.steps[0].state, StepState::Confirmed);
    assert_eq!(execution.steps[1].state, StepState::Rejected);
    assert!(b.schema_snapshot(table("s26_first")).await.unwrap().exists);
    assert!(!b.schema_snapshot(table("s26_second")).await.unwrap().exists);

    let plan = step(
        &*a,
        create("s26_raced", vec![column("x", ColumnType::Integer, None)]),
    )
    .await;
    sql(&*b, "CREATE TABLE s26_raced (winner INT PRIMARY KEY)").await;
    let stale = a.schema_apply(vec![plan], marker.clone()).await.unwrap();
    assert_eq!(stale.outcome, Outcome::Failed);
    assert_eq!(stale.steps[0].state, StepState::NotRun);
    assert_eq!(
        stale.steps[0].error.as_deref(),
        Some(ErrorCode::SCHEMA_NAME_CONFLICT.as_str())
    );
    assert_eq!(
        b.schema_snapshot(table("s26_raced"))
            .await
            .unwrap()
            .primary_key,
        ["winner"]
    );

    let denied = reader
        .schema_snapshot(table("s26_permissions_only"))
        .await
        .unwrap();
    assert_eq!(
        denied.actions["create_table"],
        Availability::PermissionDenied
    );
    let denied = reader
        .schema_inspect(create(
            "s26_permissions_only",
            vec![column("x", ColumnType::Integer, None)],
        ))
        .await
        .err()
        .expect("native CREATE permission is required");
    assert_eq!(denied.code(), ErrorCode::METADATA_PERMISSION_DENIED);
    a.close().await.unwrap();
    assert!(b.schema_recovery_stopped(marker).await.unwrap());
    sql(&*b, "DROP TABLE s26_first, s26_raced").await;
    b.close().await.unwrap();
    reader.close().await.unwrap();
}

#[tokio::test]
async fn native_modes_block_ddl_and_verified_modes_preserve_literals() {
    let Some(port) = fixture_port() else { return };
    let a = session(port, OWNER).await;
    let b = session(port, OWNER).await;
    let marker = a.schema_recovery_marker().await.unwrap();
    sql(
        &*a,
        "DROP TABLE IF EXISTS s26_tx_test, s26_named, s26_tx_data",
    )
    .await;
    let plan = step(
        &*a,
        create("s26_tx_test", vec![column("x", ColumnType::Integer, None)]),
    )
    .await;
    sql(&*a, "CREATE TABLE s26_tx_data (id INT PRIMARY KEY)").await;
    sql(&*a, "SET autocommit=0").await;
    sql(&*a, "INSERT INTO s26_tx_data VALUES (1)").await;
    let blocked = a
        .schema_apply(vec![plan.clone()], marker.clone())
        .await
        .unwrap_err();
    assert_eq!(blocked.code(), ErrorCode::TRANSACTION_ALREADY_ACTIVE);
    let observed = b
        .execute(request("SELECT id FROM s26_tx_data"))
        .await
        .unwrap();
    assert_eq!(
        observed.first_batch.unwrap().rows,
        Vec::<sqarvo_driver_api::Row>::new()
    );
    sql(&*a, "ROLLBACK").await;
    sql(&*a, "SET autocommit=1").await;
    sql(
        &*a,
        "SET SESSION sql_mode=CONCAT(@@sql_mode,',NO_BACKSLASH_ESCAPES')",
    )
    .await;
    assert_eq!(
        a.schema_snapshot(table("s26_tx_test"))
            .await
            .unwrap()
            .actions["create_table"],
        Availability::Unknown
    );
    let blocked = a.schema_apply(vec![plan], marker.clone()).await.unwrap();
    assert_eq!(blocked.steps[0].state, StepState::NotRun);
    sql(&*a, "SET SESSION sql_mode=DEFAULT").await;
    assert!(
        !b.schema_snapshot(table("s26_tx_test"))
            .await
            .unwrap()
            .exists
    );

    let literal = "quoted ' 汉 \\ literal";
    let with_default = step(
        &*a,
        create(
            "s26_named",
            vec![column(
                "value`引用",
                ColumnType::Varchar(32),
                Some(Literal::Text(literal.into())),
            )],
        ),
    )
    .await;
    assert_eq!(
        a.schema_apply(vec![with_default], marker.clone())
            .await
            .unwrap()
            .outcome,
        Outcome::Succeeded
    );
    sql(&*b, "INSERT INTO s26_named VALUES (DEFAULT)").await;
    let observed = b
        .execute(request("SELECT `value``引用` FROM s26_named"))
        .await
        .unwrap();
    let row = &observed.first_batch.unwrap().rows[0];
    assert_eq!(row[0].value, Value::Text(literal.into()));

    sql(&*b, "DROP TABLE s26_named, s26_tx_data").await;
    a.close().await.unwrap();
    b.close().await.unwrap();
}

#[tokio::test]
async fn native_view_alter_uses_optimistic_policy_and_rejects_forged_native_lock() {
    let Some(port) = fixture_port() else { return };
    let writer = session(port, OWNER).await;
    let observer = session(port, OWNER).await;
    sql(
        &*writer,
        "DROP VIEW IF EXISTS s30_guard_dependent, s30_guard_view",
    )
    .await;
    sql(&*writer, "DROP TABLE IF EXISTS s30_guard_source").await;
    sql(
        &*writer,
        "CREATE TABLE s30_guard_source (id INT PRIMARY KEY) ENGINE=InnoDB",
    )
    .await;
    sql(&*writer, "INSERT INTO s30_guard_source VALUES (7), (12)").await;
    sql(
        &*writer,
        "CREATE ALGORITHM=MERGE SQL SECURITY INVOKER VIEW s30_guard_view (kept_id) AS
         SELECT id FROM s30_guard_source WHERE id=7 WITH LOCAL CHECK OPTION",
    )
    .await;
    sql(
        &*writer,
        "CREATE VIEW s30_guard_dependent AS SELECT kept_id FROM s30_guard_view",
    )
    .await;
    let target = SchemaTarget {
        catalog: DATABASE.into(),
        schema: None,
        kind: SchemaKind::View,
        name: "s30_guard_view".into(),
    };
    let original = observer.schema_snapshot(target.clone()).await.unwrap();
    let plan = schema_policy_is_enforced(
        &*writer,
        target.clone(),
        Action::AlterView {
            query: format!("SELECT id AS kept_id FROM {DATABASE}.s30_guard_source WHERE id=12"),
        },
        ExecutionPolicy {
            atomicity: Atomicity::ImplicitCommit,
            protection: ConcurrencyProtection::Optimistic,
        },
    )
    .await
    .unwrap();
    assert!(plan.sql.starts_with("ALTER "));
    assert!(plan.sql.contains("WITH LOCAL CHECK OPTION"));
    let marker = writer.schema_recovery_marker().await.unwrap();
    let unchanged = observer.schema_snapshot(target.clone()).await.unwrap();
    assert_eq!(unchanged.native_definition, original.native_definition);
    let rows = observer
        .execute(request("SELECT kept_id FROM s30_guard_view"))
        .await
        .unwrap()
        .first_batch
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0].value, Value::Int(7));

    let applied = writer.schema_apply(vec![plan], marker).await.unwrap();
    assert_eq!(applied.outcome, Outcome::Succeeded, "{applied:?}");
    assert_eq!(applied.steps[0].state, StepState::Confirmed);
    let current = observer.schema_snapshot(target).await.unwrap();
    assert_ne!(current.native_definition, original.native_definition);
    assert_eq!(current.columns[0].name, "kept_id");
    for property in [
        "algorithm",
        "security_type",
        "check_option",
        "character_set_client",
        "collation_connection",
    ] {
        assert_eq!(current.options[property], original.options[property]);
    }
    let rows = observer
        .execute(request("SELECT kept_id FROM s30_guard_dependent"))
        .await
        .unwrap()
        .first_batch
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0].value, Value::Int(12));
    sql(&*writer, "DROP VIEW s30_guard_dependent, s30_guard_view").await;
    sql(&*writer, "DROP TABLE s30_guard_source").await;
    writer.close().await.unwrap();
    observer.close().await.unwrap();
}

#[tokio::test]
async fn snapshot_limit_is_an_error_and_releases_the_read_transaction() {
    let Some(port) = fixture_port() else { return };
    let a = session(port, OWNER).await;
    sql(&*a, "DROP TABLE IF EXISTS s26_snapshot_limit").await;
    let columns = (0..513)
        .map(|i| format!("c{i} INT"))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &*a,
        &format!("CREATE TABLE s26_snapshot_limit ({columns}) ENGINE=InnoDB"),
    )
    .await;
    let error = a
        .schema_snapshot(table("s26_snapshot_limit"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::SCHEMA_LIMIT);
    assert_eq!(
        a.session_context().await.unwrap().transaction_open,
        Some(false)
    );
    sql(&*a, "DROP TABLE s26_snapshot_limit").await;
    a.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires the MariaDB DDL acknowledgment proxy"]
async fn actual_acknowledgment_loss_is_unknown_until_an_independent_read() {
    let direct_port = fixture_port().expect("set the direct MariaDB fixture port");
    let proxied_port: u16 = std::env::var("SQARVO_S26_MARIADB_PROXY_PORT")
        .expect("set the isolated acknowledgment proxy port")
        .parse()
        .expect("valid loopback port");
    let writer = session(proxied_port, OWNER).await;
    let observer = session(direct_port, OWNER).await;
    let target = table("ddl_ack_unknown");
    sql(&*observer, "DROP TABLE IF EXISTS ddl_ack_unknown").await;
    let plan = step(
        &*writer,
        create(
            &target.name,
            vec![column("value", ColumnType::Integer, None)],
        ),
    )
    .await;
    let marker = writer.schema_recovery_marker().await.unwrap();
    assert!(
        !observer
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
    );
    let execution = writer
        .schema_apply(vec![plan.clone()], marker.clone())
        .await
        .unwrap();
    assert_eq!(execution.outcome, Outcome::Unknown);
    assert_eq!(execution.steps[0].state, StepState::Unconfirmed);
    assert!(observer.schema_snapshot(target).await.unwrap().exists);
    assert!(
        observer
            .schema_apply(vec![plan], marker.clone())
            .await
            .is_err()
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !observer
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the original database worker stopped");
    sql(&*observer, "DROP TABLE ddl_ack_unknown").await;
    observer.close().await.unwrap();
}

#[tokio::test]
async fn contended_structure_read_finishes_at_its_deadline() {
    let Some(port) = fixture_port() else { return };
    let locker = session(port, OWNER).await;
    let observer = session(port, OWNER).await;
    sql(&*locker, "DROP TABLE IF EXISTS s26_read_deadline").await;
    sql(
        &*locker,
        "CREATE TABLE s26_read_deadline (id INT PRIMARY KEY)",
    )
    .await;
    sql(&*locker, "LOCK TABLES s26_read_deadline WRITE").await;
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        observer.schema_snapshot(table("s26_read_deadline")),
    )
    .await
    .expect("the SCHEMA read respects its own deadline")
    .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Timeout);
    sql(&*locker, "UNLOCK TABLES").await;
    assert!(
        locker
            .schema_snapshot(table("s26_read_deadline"))
            .await
            .unwrap()
            .exists
    );
    sql(&*locker, "DROP TABLE s26_read_deadline").await;
    locker.close().await.unwrap();
}
