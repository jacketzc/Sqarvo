use super::*;
use crate::session::SqliteSession;
#[cfg(unix)]
use sqarvo_common::QueryId;
use sqarvo_driver_api::DriverSession;
#[cfg(unix)]
use sqarvo_driver_api::ddl::{Column, ColumnType, Literal};
#[cfg(unix)]
use sqarvo_driver_api::{ExecuteRequest, IsolationLevel, TransactionOptions};

fn target(table: &str) -> SchemaTarget {
    SchemaTarget {
        catalog: MAIN_DATABASE.into(),
        schema: None,
        kind: SchemaKind::Table,
        name: table.into(),
    }
}

#[cfg(unix)]
fn column(name: &str, default: Option<Literal>) -> Column {
    Column {
        name: name.into(),
        kind: ColumnType::Text,
        nullable: true,
        default,
        identity: false,
    }
}

async fn fixture(sql: &str, read_only: bool) -> (tempfile::TempDir, Connection, SqliteSession) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("schema.sqlite");
    let observer = Connection::open(&path).unwrap();
    observer.execute_batch(sql).unwrap();
    let session = SqliteSession::connect(path.to_str().unwrap().into(), read_only)
        .await
        .unwrap();
    (directory, observer, session)
}

#[cfg(unix)]
async fn plan(session: &SqliteSession, table: &str, action: Action) -> Step {
    let original = session.schema_snapshot(target(table)).await.unwrap();
    let change = Change {
        database: MAIN_DATABASE.into(),
        table: original.target.name.clone(),
        action,
    };
    let syntax = session.ddl_syntax().unwrap();
    let inspection = session.schema_inspect(change.clone()).await.unwrap();
    assert!(matches!(
        check_inspection(&change, &inspection.metadata, &syntax).unwrap(),
        Effect::Apply
    ));
    let sql = compile(&change, &syntax).unwrap().sql;
    Step {
        guard: original.guard().unwrap(),
        policy: inspection.policy,
        target: original.target,
        change,
        sql,
    }
}

#[cfg(unix)]
async fn raw(session: &SqliteSession, sql: &str) {
    session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.into(),
            max_rows: None,
            timeout: None,
        })
        .await
        .unwrap();
}

#[cfg(unix)]
fn has_column(observer: &Connection, table: &str, column: &str) -> bool {
    observer
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo(?1, 'main') WHERE name = ?2)",
            [table, column],
            |row| row.get(0),
        )
        .unwrap()
}

#[cfg(unix)]
fn has_table(observer: &Connection, table: &str) -> bool {
    observer
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = ?)",
            [table],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn native_snapshot_preserves_structure() {
    let (_directory, _observer, session) = fixture(
        r"
        CREATE TABLE parent(a INTEGER, b INTEGER, PRIMARY KEY(a,b)) WITHOUT ROWID;
        CREATE TABLE child(
            id INTEGER PRIMARY KEY AUTOINCREMENT, a INTEGER, b INTEGER,
            absent TEXT, explicit_null TEXT DEFAULT NULL,
            txt TEXT COLLATE NOCASE DEFAULT 'NULL',
            clock TEXT DEFAULT CURRENT_TIMESTAMP,
            v TEXT GENERATED ALWAYS AS (substr(txt, 1, 2)) VIRTUAL,
            s TEXT GENERATED ALWAYS AS (txt || '!') STORED,
            CONSTRAINT child_check CHECK(b > 0),
            CONSTRAINT child_fk FOREIGN KEY(a,b) REFERENCES parent
                ON UPDATE CASCADE ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED,
            UNIQUE(a,b)
        ) STRICT;
        CREATE INDEX expr_index ON child(lower(txt) COLLATE NOCASE DESC) WHERE txt IS NOT NULL;
        CREATE TRIGGER child_trigger AFTER UPDATE ON child BEGIN SELECT 'x;y'; END;
        CREATE VIEW child_view AS SELECT id,txt FROM child;
        INSERT INTO child(txt) VALUES ('fixture');
    ",
        false,
    )
    .await;
    let original = session.schema_snapshot(target("CHILD")).await.unwrap();
    assert_eq!(original.target.name, "child");
    let native = original.native_definition.as_deref().unwrap();
    assert!(native.contains("DEFERRABLE INITIALLY DEFERRED"));
    assert!(native.contains("CONSTRAINT child_check CHECK"));
    assert_eq!(original.options["sqlite.strict"], "true");
    assert_eq!(original.primary_key, ["id"]);
    assert_eq!(original.columns[0].nullable, Some(false));
    assert_eq!(
        original.columns[0].properties["sqlite.autoincrement"],
        "true"
    );
    assert_eq!(original.columns[3].default, DefaultValue::Absent);
    assert_eq!(original.columns[4].default, DefaultValue::Null);
    assert_eq!(
        original.columns[5].default,
        DefaultValue::Constant("'NULL'".into())
    );
    assert_eq!(original.columns[5].properties["collation"], "NOCASE");
    assert_eq!(
        original.columns[6].default,
        DefaultValue::Expression("CURRENT_TIMESTAMP".into())
    );
    assert_eq!(
        original.columns[7].properties["sqlite.column_kind"],
        "virtual"
    );
    assert_eq!(
        original.columns[8].properties["sqlite.column_kind"],
        "stored"
    );
    assert!(native.contains("AS (substr(txt, 1, 2)) VIRTUAL"));
    assert_eq!(
        original.coverage["generation_expressions"],
        Availability::Unknown
    );
    assert_eq!(
        original.columns[8].properties["generation_expression"],
        "txt || '!'"
    );
    assert_constraints_and_indexes(&original);
    assert_eq!(original.actions["drop_column"], Availability::Unknown);

    let parent = session.schema_snapshot(target("parent")).await.unwrap();
    assert_eq!(parent.options["sqlite.without_rowid"], "true");
    assert!(parent.dependencies.iter().any(|dependency| {
        dependency.kind == "referencing_table" && dependency.name == "child"
    }));
    let view = session
        .schema_snapshot(SchemaTarget {
            kind: SchemaKind::View,
            ..target("child_view")
        })
        .await
        .unwrap();
    assert_eq!(view.columns.len(), 2);
    assert_eq!(view.actions["drop_table"], Availability::Unsupported);
    assert!(
        view.native_definition
            .unwrap()
            .contains("SELECT id,txt FROM child")
    );
}

fn assert_constraints_and_indexes(original: &Snapshot) {
    let index = original
        .indexes
        .iter()
        .find(|index| index.name == "expr_index")
        .unwrap();
    assert_eq!(index.properties["sqlite.partial"], "true");
    assert_eq!(
        original.coverage["index_expressions"],
        Availability::Unknown
    );
    assert_eq!(index.parts[0].properties["sqlite.part_kind"], "expression");
    assert_eq!(index.parts[0].properties["collation"], "NOCASE");
    assert_eq!(index.parts[0].properties["descending"], "true");
    assert!(
        index
            .native_definition
            .as_ref()
            .unwrap()
            .contains("WHERE txt IS NOT NULL")
    );
    let check = original
        .constraints
        .iter()
        .find(|constraint| constraint.kind == "check")
        .unwrap();
    assert_eq!(check.name.as_deref(), Some("child_check"));
    assert_eq!(check.properties["expression"], "b > 0");
    let fk = original
        .constraints
        .iter()
        .find(|constraint| constraint.kind == "foreign_key")
        .unwrap();
    assert_eq!(fk.columns, ["a", "b"]);
    assert_eq!(fk.referenced_columns, [None, None]);
    assert_eq!(fk.properties["referenced_table"], "parent");
    assert_eq!(fk.properties["on_update"], "CASCADE");
    assert_eq!(fk.properties["on_delete"], "SET NULL");
    assert!(
        original
            .constraints
            .iter()
            .any(|constraint| constraint.kind == "unique")
    );
    assert!(original.dependencies.iter().any(|dependency| {
        dependency.kind == "trigger"
            && dependency
                .native_definition
                .as_ref()
                .unwrap()
                .contains("x;y")
    }));
}

#[tokio::test]
async fn native_fingerprint_excludes_statistics() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE t(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT); CREATE INDEX i ON t(name);",
        false,
    ).await;
    let original = session.schema_snapshot(target("t")).await.unwrap();
    observer
        .execute_batch("INSERT INTO t(name) VALUES ('sample'); ANALYZE")
        .unwrap();
    let statistics = session.schema_snapshot(target("t")).await.unwrap();
    assert_eq!(
        original.guard().unwrap().fingerprint,
        statistics.guard().unwrap().fingerprint
    );
    assert_ne!(original.concurrency, statistics.concurrency);
    observer
        .execute_batch("ALTER TABLE t ADD COLUMN outsider TEXT")
        .unwrap();
    let changed = session.schema_snapshot(target("t")).await.unwrap();
    assert_ne!(
        original.guard().unwrap().fingerprint,
        changed.guard().unwrap().fingerprint
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_wal_creation_proof_expires_after_replacement_with_restored_cookie() {
    let (_directory, observer, session) = fixture("PRAGMA journal_mode = WAL", false).await;
    let name = "created_in_wal";
    let create = plan(
        &session,
        name,
        Action::CreateTable {
            columns: vec![column("id", None)],
            primary_key: Vec::new(),
            unique_constraints: Vec::new(),
            if_not_exists: false,
        },
    )
    .await;
    let marker = session.schema_recovery_marker().await.unwrap();
    assert_eq!(
        session
            .schema_apply(vec![create], marker)
            .await
            .unwrap()
            .outcome,
        Outcome::Succeeded
    );
    let original = session.schema_snapshot(target(name)).await.unwrap();
    assert!(original.creation_evidence.is_some());
    let cookie: i32 = observer
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    observer
        .execute_batch("BEGIN IMMEDIATE; DROP TABLE created_in_wal")
        .unwrap();
    observer
        .execute_batch(original.native_definition.as_deref().unwrap())
        .unwrap();
    observer
        .pragma_update(None, "schema_version", cookie)
        .unwrap();
    observer.execute_batch("COMMIT").unwrap();

    let replacement = session.schema_snapshot(target(name)).await.unwrap();
    assert_eq!(
        replacement.identity_evidence(),
        original.identity_evidence()
    );
    assert_eq!(replacement.guard().unwrap(), original.guard().unwrap());
    assert_eq!(replacement.creation_evidence, None);
}

#[cfg(unix)]
#[tokio::test]
async fn supported_typed_actions_change_the_real_database_in_order() {
    let (_directory, observer, session) = fixture("", false).await;
    let table = "odd.\"table";
    let marker = session.schema_recovery_marker().await.unwrap();
    let changes = [
        Action::CreateTable {
            columns: vec![column(
                "payload",
                Some(Literal::Text("hello';world".into())),
            )],
            primary_key: Vec::new(),
            unique_constraints: Vec::new(),
            if_not_exists: false,
        },
        Action::AddColumn {
            column: column("extra", None),
        },
        Action::RenameColumn {
            column_name: "extra".into(),
            new_name: "renamed".into(),
        },
        Action::CreateIndex {
            index: "odd.\"index".into(),
            columns: vec!["renamed".into()],
            unique: false,
        },
        Action::DropIndex {
            index: "odd.\"index".into(),
        },
        Action::DropColumn {
            column_name: "renamed".into(),
        },
        Action::RenameTable {
            new_table: "new table".into(),
        },
    ];
    let absent = session.schema_snapshot(target(table)).await.unwrap();
    assert!(!absent.exists);
    assert_eq!(absent.actions["create_table"], Availability::Available);
    for (position, action) in changes.into_iter().enumerate() {
        let step = plan(&session, table, action).await;
        if position == 0 {
            assert!(!has_table(&observer, table));
        }
        let result = session
            .schema_apply(vec![step], marker.clone())
            .await
            .unwrap();
        assert_eq!(
            result.outcome,
            Outcome::Succeeded,
            "step {position}: {result:?}"
        );
        assert_eq!(result.steps[0].state, StepState::Confirmed);
        match position {
            0 => {
                let default: String = observer
                    .query_row(
                        "SELECT dflt_value FROM pragma_table_xinfo(?1,'main') WHERE name='payload'",
                        [table],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(default, "'hello'';world'");
            }
            1 => assert!(has_column(&observer, table, "extra")),
            2 => assert!(has_column(&observer, table, "renamed")),
            3 | 4 => {
                let index_exists: bool = observer.query_row(
                    "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name = 'odd.\"index' AND type = 'index')",
                    [], |row| row.get(0),
                ).unwrap();
                assert_eq!(index_exists, position == 3);
            }
            5 => assert!(!has_column(&observer, table, "renamed")),
            6 => {
                assert!(!has_table(&observer, table));
                assert!(has_table(&observer, "new table"));
            }
            _ => unreachable!(),
        }
    }
    let drop = plan(
        &session,
        "new table",
        Action::DropTable { if_exists: false },
    )
    .await;
    assert_eq!(
        session
            .schema_apply(vec![drop], marker)
            .await
            .unwrap()
            .outcome,
        Outcome::Succeeded
    );
    assert!(!has_table(&observer, "new table"));
}

#[cfg(unix)]
#[tokio::test]
async fn native_add_backfills_literal_and_rename_preserves_table_evidence() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES (21);",
        false,
    )
    .await;
    let marker = session.schema_recovery_marker().await.unwrap();
    let add = plan(
        &session,
        "t",
        Action::AddColumn {
            column: Column {
                nullable: false,
                ..column("extra", Some(Literal::Text("existing ' row".into())))
            },
        },
    )
    .await;
    assert!(!has_column(&observer, "t", "extra"));
    let applied = session
        .schema_apply(vec![add], marker.clone())
        .await
        .unwrap();
    assert_eq!(applied.outcome, Outcome::Succeeded);

    let rename = plan(
        &session,
        "t",
        Action::RenameTable {
            new_table: "renamed".into(),
        },
    )
    .await;
    let before = rename.guard.clone();
    let applied = session.schema_apply(vec![rename], marker).await.unwrap();
    assert_eq!(applied.outcome, Outcome::Succeeded);
    let renamed = session.schema_snapshot(target("renamed")).await.unwrap();
    assert!(before.object_identity.is_some());
    assert_eq!(renamed.object_identity, before.object_identity);
    assert_eq!(
        renamed.catalog_sequence,
        before
            .catalog_sequence
            .map(|sequence| sequence.wrapping_add(1))
    );
    assert!(!has_table(&observer, "t"));
    let row: (i64, String) = observer
        .query_row("SELECT id, extra FROM renamed", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(row, (21, "existing ' row".into()));
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_rolls_back_a_successful_statement_after_native_rejection() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE t(value TEXT); INSERT INTO t VALUES ('dupe'), ('dupe');",
        false,
    )
    .await;
    let first = plan(
        &session,
        "t",
        Action::AddColumn {
            column: column("new_column", None),
        },
    )
    .await;
    let second = plan(
        &session,
        "t",
        Action::CreateIndex {
            index: "unique_index".into(),
            columns: vec!["value".into()],
            unique: true,
        },
    )
    .await;
    let marker = session.schema_recovery_marker().await.unwrap();
    let result = session
        .schema_apply(vec![first, second], marker)
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Failed);
    assert_eq!(result.steps[0].state, StepState::RolledBack);
    assert_eq!(result.steps[1].state, StepState::Rejected);
    assert!(!has_column(&observer, "t", "new_column"));
    assert!(
        !session
            .session_context()
            .await
            .unwrap()
            .transaction_open
            .unwrap()
    );
    let rows: i64 = observer
        .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 2);
}

#[cfg(unix)]
#[tokio::test]
async fn real_schema_change_lock_and_transaction_make_previewed_plan_unusable() {
    let (_directory, observer, session) = fixture("CREATE TABLE t(id INTEGER);", false).await;
    raw(&session, "PRAGMA busy_timeout = 0").await;
    let planned = plan(
        &session,
        "t",
        Action::AddColumn {
            column: column("after_preview", None),
        },
    )
    .await;
    let marker = session.schema_recovery_marker().await.unwrap();
    observer
        .execute_batch("BEGIN IMMEDIATE; ALTER TABLE t ADD COLUMN from_other TEXT;")
        .unwrap();
    assert_eq!(
        session
            .schema_apply(vec![planned.clone()], marker.clone())
            .await
            .unwrap_err()
            .code(),
        crate::error::SQLITE_BUSY
    );
    observer.execute_batch("COMMIT").unwrap();
    assert_eq!(
        session
            .schema_apply(vec![planned], marker.clone())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    assert!(!has_column(&observer, "t", "after_preview"));

    let new_plan = plan(
        &session,
        "t",
        Action::AddColumn {
            column: column("after_preview", None),
        },
    )
    .await;
    let txn = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Serializable,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        session
            .schema_apply(vec![new_plan.clone()], marker.clone())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::TRANSACTION_ALREADY_ACTIVE
    );
    assert!(
        session
            .session_context()
            .await
            .unwrap()
            .transaction_open
            .unwrap()
    );
    session.rollback_transaction(&txn).await.unwrap();
    assert_eq!(
        session
            .schema_apply(vec![new_plan], marker)
            .await
            .unwrap()
            .outcome,
        Outcome::Succeeded
    );
    assert!(has_column(&observer, "t", "after_preview"));
}

#[tokio::test]
async fn actual_read_only_permissions_degrade_write_capabilities() {
    let (_directory, _observer, session) = fixture("CREATE TABLE t(id INTEGER);", true).await;
    assert_eq!(
        session.schema_snapshot(target("t")).await.unwrap().actions["drop_table"],
        Availability::PermissionDenied
    );
    let inspection = session
        .schema_inspect(Change {
            database: MAIN_DATABASE.into(),
            table: "t".into(),
            action: Action::DropTable { if_exists: false },
        })
        .await;
    assert_eq!(
        inspection.err().unwrap().category(),
        ErrorCategory::PermissionDenied
    );
}

#[cfg(unix)]
#[tokio::test]
async fn recovery_proves_same_file_and_requires_the_write_lock() {
    let (directory, observer, original) = fixture("CREATE TABLE t(id INTEGER);", false).await;
    let marker = original.schema_recovery_marker().await.unwrap();
    let path = directory.path().join("schema.sqlite");
    let recovery = SqliteSession::connect(path.to_str().unwrap().into(), false)
        .await
        .unwrap();
    assert_eq!(
        recovery.schema_recovery_marker().await.unwrap().scope,
        marker.scope
    );
    assert!(
        !original
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
    );
    original.close().await.unwrap();
    raw(&recovery, "PRAGMA busy_timeout = 0").await;
    observer.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(
        recovery
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap_err()
            .code(),
        crate::error::SQLITE_BUSY
    );
    observer.execute_batch("ROLLBACK").unwrap();
    assert!(
        recovery
            .schema_recovery_stopped(marker.clone())
            .await
            .unwrap()
    );

    std::fs::rename(&path, path.with_extension("previous")).unwrap();
    let replacement = Connection::open(&path).unwrap();
    replacement
        .execute_batch("CREATE TABLE t(id INTEGER);")
        .unwrap();
    assert!(recovery.schema_recovery_marker().await.is_err());
    let replacement_session = SqliteSession::connect(path.to_str().unwrap().into(), false)
        .await
        .unwrap();
    assert!(
        !replacement_session
            .schema_recovery_stopped(marker)
            .await
            .unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn temp_dependencies_and_non_atomic_journaling_prevent_apply() {
    let (_directory, observer, session) = fixture("CREATE TABLE t(id INTEGER);", false).await;
    let draft = Action::AddColumn {
        column: column("extra", None),
    };
    let original = plan(&session, "t", draft.clone()).await;
    let marker = session.schema_recovery_marker().await.unwrap();
    raw(
        &session,
        "CREATE TEMP TRIGGER shadow AFTER INSERT ON main.t BEGIN SELECT 1; END",
    )
    .await;
    assert_eq!(
        session.schema_snapshot(target("t")).await.unwrap().actions["add_column"],
        Availability::Unknown,
    );
    assert_eq!(
        session
            .schema_apply(vec![original], marker.clone())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE,
    );
    raw(&session, "DROP TRIGGER temp.shadow").await;
    let next = plan(&session, "t", draft).await;
    raw(&session, "PRAGMA main.journal_mode = OFF").await;
    assert_eq!(
        session.schema_snapshot(target("t")).await.unwrap().actions["add_column"],
        Availability::Unknown,
    );
    assert_eq!(
        session
            .schema_apply(vec![next], marker)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::CAPABILITY_UNSUPPORTED,
    );
    assert!(!has_column(&observer, "t", "extra"));
}

#[tokio::test]
async fn schema_read_rejects_oversize_instead_of_returning_truncated_structure() {
    let columns = (0..=MAX_GROUP_ITEMS)
        .map(|index| format!("field{index} TEXT"))
        .collect::<Vec<_>>()
        .join(", ");
    let (_directory, _observer, session) =
        fixture(&format!("CREATE TABLE t ({columns});"), false).await;
    assert_eq!(
        session
            .schema_snapshot(target("t"))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_LIMIT
    );
}

#[cfg(unix)]
fn view_target(name: &str) -> SchemaTarget {
    SchemaTarget {
        kind: SchemaKind::View,
        ..target(name)
    }
}

#[cfg(unix)]
async fn alter_view_plan(session: &SqliteSession, name: &str, query: &str) -> Step {
    let original = session.schema_snapshot(view_target(name)).await.unwrap();
    assert_eq!(original.actions["alter_view"], Availability::Available);
    let change = Change {
        database: original.target.catalog.clone(),
        table: original.target.name.clone(),
        action: Action::AlterView {
            query: query.into(),
        },
    };
    let syntax = session.ddl_syntax().unwrap();
    let inspection = session.schema_inspect(change.clone()).await.unwrap();
    assert!(matches!(
        check_inspection(&change, &inspection.metadata, &syntax).unwrap(),
        Effect::Apply
    ));
    let sql = sqarvo_driver_api::ddl::view::compile_alter(
        &change,
        &syntax,
        original.native_definition.as_deref().unwrap(),
    )
    .unwrap()
    .sql;
    Step {
        guard: original.guard().unwrap(),
        policy: inspection.policy,
        target: original.target,
        change,
        sql,
    }
}

#[cfg(unix)]
fn view_ddl(observer: &Connection, name: &str) -> String {
    observer
        .query_row(
            "SELECT sql FROM main.sqlite_schema WHERE type = 'view' AND name = ?",
            [name],
            |row| row.get(0),
        )
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn alter_view_preserves_explicit_columns_and_reads_new_rows() {
    let (_directory, observer, session) = fixture(
        r#"
        CREATE TABLE source(id INTEGER PRIMARY KEY);
        INSERT INTO source VALUES (7), (17);
        CREATE VIEW "Report View" ("Output ID") AS SELECT id FROM source WHERE id = 7;
        "#,
        false,
    )
    .await;
    let query = "SELECT id * 2 FROM source WHERE id = 17";
    let before = session
        .schema_snapshot(view_target("Report View"))
        .await
        .unwrap()
        .identity_evidence()
        .unwrap();
    let plan = sqarvo_driver_testkit::schema_policy_is_enforced(
        &session,
        view_target("Report View"),
        Action::AlterView {
            query: query.into(),
        },
        EXECUTION_POLICY,
    )
    .await
    .unwrap();
    assert!(
        plan.sql
            .starts_with("DROP VIEW \"main\".\"Report View\";\nCREATE VIEW ")
    );
    let row = || {
        observer
            .query_row(r#"SELECT "Output ID" FROM "Report View""#, [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(row(), 7);
    let marker = session.schema_recovery_marker().await.unwrap();
    let execution = session.schema_apply(vec![plan], marker).await.unwrap();
    assert_eq!(execution.outcome, Outcome::Succeeded);
    assert_eq!(execution.steps[0].state, StepState::Confirmed);
    assert_eq!(row(), 34);

    let readback = session
        .schema_snapshot(view_target("Report View"))
        .await
        .unwrap();
    assert_eq!(readback.view_query.as_deref(), Some(query));
    assert_eq!(readback.columns[0].name, "Output ID");
    assert_eq!(readback.actions["alter_view"], Availability::Available);
    assert_ne!(
        readback.identity_evidence().as_deref(),
        Some(before.as_str())
    );
    let native = view_ddl(&observer, "Report View");
    assert_eq!(readback.native_definition.as_deref(), Some(native.as_str()));
    assert!(native.contains(r#"("Output ID")"#));
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_view_resolution_and_blocked_commit_restore_exact_sqlite_definition() {
    let (_directory, observer, session) =
        fixture("CREATE VIEW report(value) AS SELECT 7;", false).await;
    let original = view_ddl(&observer, "report");
    let marker = session.schema_recovery_marker().await.unwrap();
    let bad_plan = alter_view_plan(&session, "report", "SELECT id FROM missing").await;
    let execution = session
        .schema_apply(vec![bad_plan], marker.clone())
        .await
        .unwrap();
    assert_eq!(execution.outcome, Outcome::Failed);
    assert_eq!(execution.steps[0].state, StepState::RolledBack);
    assert_eq!(
        execution.steps[0].error.as_deref(),
        Some("schema.statement_rejected")
    );
    assert_eq!(view_ddl(&observer, "report"), original);

    raw(&session, "PRAGMA busy_timeout = 0").await;
    let blocked_commit = alter_view_plan(&session, "report", "SELECT 9").await;
    observer.execute_batch("BEGIN DEFERRED").unwrap();
    assert_eq!(view_ddl(&observer, "report"), original);
    let execution = session
        .schema_apply(vec![blocked_commit], marker.clone())
        .await
        .unwrap();
    assert_eq!(execution.outcome, Outcome::Failed);
    assert_eq!(execution.steps[0].state, StepState::RolledBack);
    assert_eq!(
        execution.steps[0].error.as_deref(),
        Some(crate::error::SQLITE_BUSY.as_str())
    );
    observer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(view_ddl(&observer, "report"), original);
    assert_eq!(
        session.session_context().await.unwrap().transaction_open,
        Some(false)
    );
    let fresh = alter_view_plan(&session, "report", "SELECT 9").await;
    let execution = session.schema_apply(vec![fresh], marker).await.unwrap();
    assert_eq!(execution.outcome, Outcome::Succeeded);
    assert_eq!(
        observer
            .query_row("SELECT value FROM report", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        9
    );
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_view_dependencies_and_recreated_identity_preclude_alteration() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE source(id); INSERT INTO source VALUES (7);
         CREATE VIEW report AS SELECT id FROM source;",
        false,
    )
    .await;
    let original = view_ddl(&observer, "report");
    let marker = session.schema_recovery_marker().await.unwrap();
    let plan = alter_view_plan(&session, "report", "SELECT 9 AS id").await;
    observer
        .execute_batch("CREATE VIEW dependent AS SELECT id FROM main.[report]")
        .unwrap();
    assert_eq!(
        session
            .schema_apply(vec![plan], marker.clone())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    let dependent = session
        .schema_snapshot(view_target("report"))
        .await
        .unwrap();
    assert_eq!(dependent.actions["alter_view"], Availability::Unknown);
    assert_eq!(dependent.options["alter_view_reason"], "dependencies");
    assert_eq!(view_ddl(&observer, "report"), original);
    assert_eq!(
        observer
            .query_row("SELECT id FROM dependent", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        7
    );
    observer.execute_batch("DROP VIEW dependent").unwrap();

    let plan = alter_view_plan(&session, "report", "SELECT 9 AS id").await;
    observer
        .execute_batch(&format!("DROP VIEW report; {original};"))
        .unwrap();
    assert_eq!(
        session
            .schema_apply(vec![plan], marker)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    assert_eq!(view_ddl(&observer, "report"), original);
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_alter_refuses_trigger_dependencies_and_read_only_sessions() {
    let (directory, observer, session) = fixture(
        "CREATE TABLE source(id); INSERT INTO source VALUES (7);
         CREATE VIEW report AS SELECT id FROM source;",
        false,
    )
    .await;
    let original = view_ddl(&observer, "report");
    let marker = session.schema_recovery_marker().await.unwrap();
    let plan = alter_view_plan(&session, "report", "SELECT 9 AS id").await;
    let installed = "CREATE TRIGGER relay INSTEAD OF UPDATE ON report
            BEGIN UPDATE source SET id = NEW.id WHERE id = OLD.id; END";
    observer.execute_batch(installed).unwrap();
    let current = session
        .schema_snapshot(view_target("report"))
        .await
        .unwrap();
    assert_eq!(current.actions["alter_view"], Availability::Unknown);
    assert_eq!(current.options["alter_view_reason"], "dependencies");
    assert_eq!(
        session
            .schema_apply(vec![plan], marker)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    assert_eq!(view_ddl(&observer, "report"), original);
    assert_eq!(
        observer
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = 'relay'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        installed
    );
    observer.execute_batch("UPDATE report SET id = 17").unwrap();
    assert_eq!(
        observer
            .query_row("SELECT id FROM report", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        17
    );
    observer.execute_batch("DROP TRIGGER relay").unwrap();
    raw(
        &session,
        "CREATE TEMP TRIGGER shadow INSTEAD OF UPDATE ON main.report BEGIN SELECT 1; END",
    )
    .await;
    let temp = session
        .schema_snapshot(view_target("report"))
        .await
        .unwrap();
    assert_eq!(temp.options["alter_view_reason"], "dependencies");

    let readonly = SqliteSession::connect(
        directory
            .path()
            .join("schema.sqlite")
            .to_str()
            .unwrap()
            .into(),
        true,
    )
    .await
    .unwrap();
    let view = readonly
        .schema_snapshot(view_target("report"))
        .await
        .unwrap();
    assert_eq!(view.actions["alter_view"], Availability::PermissionDenied);
    assert_eq!(view.actions["preview_view"], Availability::Available);
    assert_eq!(
        readonly
            .schema_inspect(Change {
                database: MAIN_DATABASE.into(),
                table: "report".into(),
                action: Action::AlterView {
                    query: "SELECT 99".into(),
                },
            })
            .await
            .err()
            .unwrap()
            .category(),
        ErrorCategory::PermissionDenied,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_alter_preserves_projection_used_by_peer_temp_trigger() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE source(id, label); INSERT INTO source VALUES (7, 'x');
         CREATE VIEW report AS SELECT id AS published, label FROM source;",
        false,
    )
    .await;
    let original = view_ddl(&observer, "report");
    observer
        .execute_batch(
            "CREATE TEMP TRIGGER relay INSTEAD OF UPDATE ON main.report
             BEGIN UPDATE source SET id = NEW.published; END",
        )
        .unwrap();
    let marker = session.schema_recovery_marker().await.unwrap();
    for invalid in [
        "SELECT id AS renamed, label FROM source",
        "SELECT label, id AS published FROM source",
    ] {
        let plan = alter_view_plan(&session, "report", invalid).await;
        let execution = session
            .schema_apply(vec![plan], marker.clone())
            .await
            .unwrap();
        assert_eq!(execution.outcome, Outcome::Failed);
        assert_eq!(execution.steps[0].state, StepState::RolledBack);
        assert_eq!(
            execution.steps[0].error.as_deref(),
            Some("schema.view_projection_changed")
        );
        assert_eq!(view_ddl(&observer, "report"), original);
    }

    let query = "SELECT id * 2 AS published, label FROM source";
    let mut tampered = alter_view_plan(&session, "report", query).await;
    tampered.sql.push_str("; DROP TABLE main.source");
    let rejected = session
        .schema_apply(vec![tampered], marker.clone())
        .await
        .unwrap();
    assert_eq!(rejected.outcome, Outcome::Failed);
    assert_eq!(rejected.steps[0].state, StepState::Rejected);
    assert_eq!(view_ddl(&observer, "report"), original);

    let correct = alter_view_plan(&session, "report", query).await;
    let execution = session.schema_apply(vec![correct], marker).await.unwrap();
    assert_eq!(execution.outcome, Outcome::Succeeded);
    observer
        .execute_batch("UPDATE report SET published = 11")
        .unwrap();
    assert_eq!(
        observer
            .query_row("SELECT published FROM report", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        22
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_alter_detects_dependencies_with_unicode_and_quoted_spelling() {
    let (_directory, observer, session) = fixture(
        r#"CREATE VIEW "R报告""页" AS SELECT 7 AS value;
           CREATE VIEW "R清单`页" AS SELECT 9 AS value;"#,
        false,
    )
    .await;
    for (name, reference) in [
        (r#"R报告"页"#, r#""r报告""页""#),
        ("R清单`页", "`r清单``页`"),
    ] {
        alter_view_plan(&session, name, "SELECT 11 AS value").await;
        observer
            .execute_batch(&format!(
                "CREATE VIEW dependent AS SELECT value FROM main.{reference}"
            ))
            .unwrap();
        let snapshot = session.schema_snapshot(view_target(name)).await.unwrap();
        assert_eq!(snapshot.options["alter_view_reason"], "dependencies");
        assert_eq!(snapshot.actions["alter_view"], Availability::Unknown);
        observer.execute_batch("DROP VIEW dependent").unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_alter_distinguishes_unrelated_fts_from_external_content_dependency() {
    let (_directory, observer, session) = fixture(
        "CREATE TABLE source(id INTEGER PRIMARY KEY, body);
         INSERT INTO source VALUES (7, 'alpha');
         CREATE VIEW report AS SELECT id, body FROM source;
         create virtual\n table unrelated using fts5(body);",
        false,
    )
    .await;
    let marker = session.schema_recovery_marker().await.unwrap();
    let allowed = alter_view_plan(
        &session,
        "report",
        "SELECT id, body FROM source WHERE id >= 7",
    )
    .await;
    assert_eq!(
        session
            .schema_apply(vec![allowed], marker.clone())
            .await
            .unwrap()
            .outcome,
        Outcome::Succeeded,
    );
    let original = view_ddl(&observer, "report");
    let plan = alter_view_plan(
        &session,
        "report",
        "SELECT id, upper(body) AS body FROM source",
    )
    .await;
    observer
        .execute_batch(
            "CREATE VIRTUAL TABLE search USING fts5(body, content='report', content_rowid='id');
             INSERT INTO search(search) VALUES('rebuild');",
        )
        .unwrap();
    let snapshot = session
        .schema_snapshot(view_target("report"))
        .await
        .unwrap();
    assert_eq!(snapshot.options["alter_view_reason"], "dependencies");
    assert_eq!(snapshot.actions["alter_view"], Availability::Unknown);
    assert_eq!(
        session
            .schema_apply(vec![plan], marker)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SCHEMA_STALE
    );
    assert_eq!(view_ddl(&observer, "report"), original);
    assert_eq!(
        observer
            .query_row(
                "SELECT body FROM search WHERE search MATCH 'alpha'",
                [],
                |row| { row.get::<_, String>(0) }
            )
            .unwrap(),
        "alpha"
    );
}
