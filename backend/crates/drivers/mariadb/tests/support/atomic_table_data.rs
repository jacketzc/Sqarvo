//! Real MariaDB regressions for native identity and atomic table data writes.
//! `SQARVO_MARIADB_URL` must point to a disposable integration database.
//! `SQARVO_MARIADB_READBACK_URL` can select a separate account with only SELECT.
//! `SQARVO_MARIADB_RAW_CATALOG` optionally names a second fixture catalog with
//! significant leading whitespace and the same grants on both accounts.
//! `SQARVO_MARIADB_INSERT_ONLY_URL` exercises column-level INSERT privileges.

use std::collections::BTreeMap;
use std::time::Duration;

use mysql_async::{Conn, Opts, prelude::Queryable};
use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_driver_api::{
    BrowseOptions, ColumnChange, ConnectionParams, Driver, DriverSession, ExecuteRequest, Filter,
    FilterCondition, FilterOperator, InsertRow, InsertRowsRequest, IsolationLevel, ObjectKind,
    ObjectRef, PageRequest, QualifiedName, ReadOnlyReason, RowChange, RowChangeCancel,
    RowChangeRequest, RowKey, SortDirection, SortKey, TlsMode, TransactionOptions, Value,
};
use sqarvo_driver_mariadb::MariaDbDriver;

struct Fixture {
    opts: Opts,
    session: Box<dyn DriverSession>,
    writer: Conn,
    reader: Conn,
}

impl Fixture {
    async fn connect() -> Option<Self> {
        let Ok(url) = std::env::var("SQARVO_MARIADB_URL") else {
            eprintln!("SKIP: SQARVO_MARIADB_URL is unset");
            return None;
        };
        let opts = Opts::from_url(&url).expect("valid disposable MariaDB options");
        let session = driver_connect(&opts).await;
        let writer = Conn::new(opts.clone()).await.unwrap();
        let read_opts = std::env::var("SQARVO_MARIADB_READBACK_URL")
            .map_or_else(|_| opts.clone(), |url| Opts::from_url(&url).unwrap());
        let reader = Conn::new(read_opts).await.unwrap();
        Some(Self {
            opts,
            session,
            writer,
            reader,
        })
    }

    fn object(&self, name: &str) -> ObjectRef {
        ObjectRef {
            session_id: self.session.session_id(),
            qualified_name: QualifiedName::new(None, None, name),
            kind: ObjectKind::Table,
        }
    }

    async fn setup(&mut self, name: &str, engine: &str) {
        self.writer
            .query_drop(format!("DROP TABLE IF EXISTS {name}"))
            .await
            .unwrap();
        self.writer
            .query_drop(format!(
                "CREATE TABLE {name} (id INT PRIMARY KEY, v INT NOT NULL, CHECK (v >= 0)) ENGINE={engine}"
            ))
            .await
            .unwrap();
        self.writer
            .query_drop(format!("INSERT INTO {name} VALUES (1,1),(2,2),(3,3)"))
            .await
            .unwrap();
    }

    async fn read(&mut self, table: &str) -> Vec<(i32, i32)> {
        self.reader
            .query(format!("SELECT id, v FROM {table} ORDER BY id"))
            .await
            .unwrap()
    }
}

async fn driver_connect(opts: &Opts) -> Box<dyn DriverSession> {
    let params = ConnectionParams {
        driver_id: "mariadb".parse().unwrap(),
        host: opts.ip_or_hostname().into(),
        port: opts.tcp_port(),
        database: opts.db_name().map(str::to_owned),
        username: opts.user().map(str::to_owned),
        credential_ref: None,
        tls: TlsMode::Disabled,
        tls_server_name: None,
        properties: BTreeMap::new(),
    };
    let secret = sqarvo_driver_api::Secret::new(opts.pass().unwrap_or_default());
    MariaDbDriver::new()
        .connect(&params, Some(&secret))
        .await
        .unwrap()
}

fn column(name: &str, value: i64) -> ColumnChange {
    ColumnChange {
        column: name.into(),
        value: Value::Int(value),
    }
}

fn update(id: i64, name: &str, value: i64) -> RowChange {
    RowChange::Update {
        key: RowKey::new(vec![Value::Int(id)]),
        changes: vec![column(name, value)],
        expected_rows_affected: 1,
    }
}

fn changes(object: ObjectRef, changes: Vec<RowChange>) -> RowChangeRequest {
    RowChangeRequest {
        object,
        changes,
        query_guard: None,
    }
}

fn insert(object: &ObjectRef, ids: &[i64]) -> InsertRowsRequest {
    InsertRowsRequest::new(
        object.clone(),
        ids.iter()
            .map(|id| InsertRow::new(vec![column("id", *id), column("v", 4)]))
            .collect(),
    )
}

const ORIGINAL: [(i32, i32); 3] = [(1, 1), (2, 2), (3, 3)];

#[tokio::test]
async fn native_identifiers_keep_same_catalog_lookalikes_distinct() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    for statement in [
        "DROP TABLE IF EXISTS ` q1``identity`, `q1``identity`",
        "CREATE TABLE ` q1``identity` (id INT PRIMARY KEY, v INT, ` v``native` INT) ENGINE=InnoDB",
        "CREATE TABLE `q1``identity` (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
        "INSERT INTO ` q1``identity` VALUES (1,100,3),(2,200,2)",
        "INSERT INTO `q1``identity` VALUES (1,300)",
    ] {
        fixture.writer.query_drop(statement).await.unwrap();
    }

    let object = fixture.object(" q1`identity");
    let metadata = fixture.session.metadata().unwrap();
    assert_eq!(
        metadata.columns(&object).await.unwrap()[2].name,
        " v`native"
    );
    assert!(
        metadata
            .ddl(&object)
            .await
            .unwrap()
            .text
            .contains("` v``native`")
    );

    let provider = fixture.session.table_data().unwrap();
    let page = provider
        .browse(
            &object,
            &PageRequest::default(),
            &BrowseOptions {
                sort: vec![SortKey {
                    column: " v`native".into(),
                    direction: SortDirection::Asc,
                }],
                filter: Some(Filter::new(vec![FilterCondition {
                    column: " v`native".into(),
                    operator: FilterOperator::Ge,
                    value: Some(Value::Int(2)),
                }])),
                ..BrowseOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.rows[0][0].value, Value::Int(2));
    assert!(!page.read_only);
    let report = provider
        .apply_row_changes(
            changes(object, vec![update(1, " v`native", 4)]),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.rows_affected(), 1);

    let native: Vec<(i32, i32)> = fixture
        .reader
        .query("SELECT v, ` v``native` FROM ` q1``identity` ORDER BY id")
        .await
        .unwrap();
    assert_eq!(native, [(100, 4), (200, 2)]);
    assert_eq!(fixture.read("`q1``identity`").await, [(1, 300)]);
}

#[tokio::test]
async fn native_catalog_name_survives_explicit_and_default_scope() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let Ok(catalog) = std::env::var("SQARVO_MARIADB_RAW_CATALOG") else {
        eprintln!("SKIP: SQARVO_MARIADB_RAW_CATALOG is unset");
        return;
    };
    let qualified = format!("`{}`.q1_catalog_probe", catalog.replace('`', "``"));
    fixture.setup(&qualified, "InnoDB").await;
    fixture.setup("q1_catalog_probe", "InnoDB").await;
    let mut object = fixture.object("q1_catalog_probe");
    object.qualified_name.catalog = Some(catalog.clone());
    let provider = fixture.session.table_data().unwrap();
    provider
        .apply_row_changes(
            changes(object, vec![update(1, "v", 4)]),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    fixture.session.use_catalog(&catalog).await.unwrap();
    assert_eq!(
        fixture
            .session
            .session_context()
            .await
            .unwrap()
            .default_catalog,
        Some(catalog)
    );
    let page = provider
        .browse(
            &fixture.object("q1_catalog_probe"),
            &PageRequest::default(),
            &BrowseOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(page.rows[0][1].value, Value::Int(4));
    assert_eq!(fixture.read(&qualified).await, [(1, 4), (2, 2), (3, 3)]);
    assert_eq!(fixture.read("q1_catalog_probe").await, ORIGINAL);
}

#[tokio::test]
async fn myisam_with_primary_key_is_browsable_and_rejects_controlled_writes() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_myisam";
    fixture.setup(table, "MyISAM").await;
    let object = fixture.object(table);
    let provider = fixture.session.table_data().unwrap();
    let page = provider
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 3);
    assert!(page.read_only);
    assert_eq!(
        page.read_only_reason,
        Some(ReadOnlyReason::DriverUnsupported)
    );

    let request = insert(&object, &[4, 1]);
    let err = provider.insert_rows(request).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::TABLE_DATA_READ_ONLY);

    let cancel = RowChangeCancel::new();
    cancel.cancel();
    let update_request = || changes(object.clone(), vec![update(1, "v", 8)]);
    let err = provider
        .apply_row_changes(update_request(), &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::TABLE_DATA_READ_ONLY);

    let tx = fixture
        .session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    let err = provider
        .apply_row_changes(update_request(), &RowChangeCancel::new())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    let err = provider
        .insert_rows(insert(&object, &[4]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    fixture.session.rollback_transaction(&tx).await.unwrap();
    assert_eq!(fixture.read(table).await, ORIGINAL);
}

#[tokio::test]
async fn innodb_failure_and_explicit_rollback_are_visible_to_independent_reader() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_innodb";
    fixture.setup(table, "InnoDB").await;
    let object = fixture.object(table);
    let provider = fixture.session.table_data().unwrap();
    let failed = provider
        .insert_rows(insert(&object, &[4, 1]))
        .await
        .unwrap();
    assert!(failed.rolled_back);
    assert_eq!(fixture.read(table).await, ORIGINAL);

    let tx = fixture
        .session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    let provider = fixture.session.table_data().unwrap();
    let changed = provider
        .apply_row_changes(
            changes(object.clone(), vec![update(1, "v", 8)]),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    let inserted = provider.insert_rows(insert(&object, &[4])).await.unwrap();
    assert!(!inserted.rolled_back);
    let inside = provider
        .browse(&object, &PageRequest::default(), &BrowseOptions::default())
        .await
        .unwrap();
    assert_eq!(inside.rows.len(), 4);
    assert_eq!(inside.rows[0][1].value, Value::Int(8));
    let error = fixture
        .writer
        .query_drop("SET STATEMENT lock_wait_timeout=1 FOR ALTER TABLE q1_innodb ENGINE=MyISAM")
        .await
        .unwrap_err();
    assert!(matches!(error, mysql_async::Error::Server(ref server) if server.code == 1205));
    fixture.session.rollback_transaction(&tx).await.unwrap();
    assert_eq!(fixture.read(table).await, ORIGINAL);
}

async fn wait_for_statement(observer: &mut Conn, pattern: &str) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let found: Option<u8> = observer
                .exec_first(
                    "SELECT 1 FROM information_schema.PROCESSLIST
                 WHERE ID <> CONNECTION_ID() AND INFO LIKE ? LIMIT 1",
                    (pattern,),
                )
                .await
                .unwrap();
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the driver reached the native lock wait");
}

#[tokio::test]
async fn engine_changed_while_dispatch_waits_is_rechecked_under_native_lock() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_changed_engine";
    fixture.setup(table, "InnoDB").await;
    let object = fixture.object(table);
    let provider = fixture.session.table_data().unwrap();
    assert!(
        !provider
            .browse(&object, &PageRequest::default(), &BrowseOptions::default())
            .await
            .unwrap()
            .read_only
    );
    fixture
        .writer
        .query_drop(format!("LOCK TABLES {table} WRITE"))
        .await
        .unwrap();
    let mut observer = Conn::new(fixture.opts.clone()).await.unwrap();
    let batch = provider.insert_rows(insert(&object, &[4]));
    let alter = async {
        wait_for_statement(&mut observer, "%SELECT 1 FROM%q1_changed_engine%LIMIT 0%").await;
        fixture
            .writer
            .query_drop(format!("ALTER TABLE {table} ENGINE=MyISAM"))
            .await
            .unwrap();
        fixture.writer.query_drop("UNLOCK TABLES").await.unwrap();
    };
    let (result, ()) = tokio::join!(batch, alter);
    assert_eq!(result.unwrap_err().code(), ErrorCode::TABLE_DATA_READ_ONLY);
    assert_eq!(fixture.read(table).await, ORIGINAL);
}

#[tokio::test]
async fn external_alter_waits_during_innodb_batch_and_cancel_rolls_back_applied_rows() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_cancel_mdl";
    fixture.setup(table, "InnoDB").await;
    fixture
        .writer
        .query_drop("START TRANSACTION")
        .await
        .unwrap();
    let _: Option<i32> = fixture
        .writer
        .query_first("SELECT id FROM q1_cancel_mdl WHERE id=2 FOR UPDATE")
        .await
        .unwrap();
    let mut observer = Conn::new(fixture.opts.clone()).await.unwrap();
    let provider = fixture.session.table_data().unwrap();
    let cancel = RowChangeCancel::new();
    let batch = provider.apply_row_changes(
        changes(
            fixture.object(table),
            vec![update(1, "v", 11), update(2, "v", 22), update(3, "v", 33)],
        ),
        &cancel,
    );
    let alter_and_cancel = async {
        wait_for_statement(&mut observer, "UPDATE%q1_cancel_mdl%").await;
        let err = observer
            .query_drop(
                "SET STATEMENT lock_wait_timeout=1 FOR ALTER TABLE q1_cancel_mdl ENGINE=MyISAM",
            )
            .await
            .unwrap_err();
        assert!(matches!(err, mysql_async::Error::Server(ref server) if server.code == 1205));
        assert!(cancel.cancel());
        fixture.writer.query_drop("ROLLBACK").await.unwrap();
    };
    let (result, ()) = tokio::join!(batch, alter_and_cancel);
    let report = result.unwrap();
    assert!(report.cancelled);
    assert_eq!(report.rows_affected(), 0);
    assert_eq!(fixture.read(table).await, ORIGINAL);
    observer
        .query_drop("ALTER TABLE q1_cancel_mdl ENGINE=MyISAM")
        .await
        .unwrap();
}

#[tokio::test]
async fn temporary_myisam_cannot_borrow_the_persistent_tables_engine() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_shadowed";
    fixture.setup(table, "InnoDB").await;
    for sql in [
        "CREATE TEMPORARY TABLE q1_shadowed (id INT PRIMARY KEY, v INT) ENGINE=MyISAM",
        "INSERT INTO q1_shadowed VALUES (1, 91)",
    ] {
        fixture
            .session
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: sql.to_owned(),
                max_rows: None,
                timeout: None,
            })
            .await
            .unwrap();
    }
    let provider = fixture.session.table_data().unwrap();
    let object = fixture.object(table);
    let error = provider
        .insert_rows(insert(&object, &[4]))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    let error = provider
        .apply_row_changes(
            changes(object, vec![update(1, "v", 90)]),
            &RowChangeCancel::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TABLE_DATA_READ_ONLY);
    let shadow_rows = fixture
        .session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: "SELECT v FROM q1_shadowed ORDER BY id".to_owned(),
            max_rows: None,
            timeout: None,
        })
        .await
        .unwrap()
        .first_batch
        .unwrap()
        .rows;
    assert_eq!(shadow_rows.len(), 1);
    assert_eq!(shadow_rows[0][0].value, Value::Int(91));
    assert_eq!(fixture.read(table).await, ORIGINAL);
}

#[tokio::test]
async fn incomplete_native_rollback_is_not_reported_as_success() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let table = "q1_with_trigger";
    let side = "q1_nontransactional_side";
    fixture.setup(table, "InnoDB").await;
    fixture.setup(side, "MyISAM").await;
    fixture
        .writer
        .query_drop(
            "CREATE TRIGGER q1_mixed_engine AFTER INSERT ON q1_with_trigger
         FOR EACH ROW INSERT INTO q1_nontransactional_side VALUES (NEW.id, NEW.v)",
        )
        .await
        .unwrap();
    let object = fixture.object(table);
    let provider = fixture.session.table_data().unwrap();

    // The first insert reaches the trigger before the second hits the primary key.
    let error = provider
        .insert_rows(insert(&object, &[4, 1]))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
    assert_eq!(fixture.read(table).await, ORIGINAL);
    assert_eq!(fixture.read(side).await.len(), 4);

    let tx = fixture
        .session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    let provider = fixture.session.table_data().unwrap();
    provider.insert_rows(insert(&object, &[5])).await.unwrap();
    for _ in 0..2 {
        let error = fixture.session.rollback_transaction(&tx).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::TRANSACTION_FAILED);
        assert!(
            error
                .message()
                .contains("Non-transactional changes may remain")
        );
    }
    assert_eq!(fixture.read(table).await, ORIGINAL);
    assert_eq!(
        fixture.read(side).await,
        [(1, 1), (2, 2), (3, 3), (4, 4), (5, 4)]
    );
    assert_eq!(
        fixture
            .session
            .session_context()
            .await
            .unwrap()
            .transaction_open,
        Some(false)
    );
}

#[tokio::test]
async fn innodb_insert_does_not_require_select_permission() {
    let Some(mut fixture) = Fixture::connect().await else {
        return;
    };
    let Ok(url) = std::env::var("SQARVO_MARIADB_INSERT_ONLY_URL") else {
        eprintln!("SKIP: SQARVO_MARIADB_INSERT_ONLY_URL is unset");
        return;
    };
    let table = "q1_grants_probe";
    fixture.setup(table, "InnoDB").await;
    let opts = Opts::from_url(&url).unwrap();
    let mut native = Conn::new(opts.clone()).await.unwrap();
    let err = native
        .query_drop("SELECT 1 FROM q1_grants_probe LIMIT 0")
        .await
        .unwrap_err();
    assert!(matches!(err, mysql_async::Error::Server(ref server) if server.code == 1142));

    let session = driver_connect(&opts).await;
    let object = ObjectRef {
        session_id: session.session_id(),
        ..fixture.object(table)
    };
    let tx = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
        })
        .await
        .unwrap();
    let report = session
        .table_data()
        .unwrap()
        .insert_rows(insert(&object, &[4]))
        .await
        .unwrap();
    assert!(!report.rolled_back);
    assert!(report.results[0].outcome.is_inserted());
    let err = fixture
        .writer
        .query_drop(
            "SET STATEMENT lock_wait_timeout=1 FOR ALTER TABLE q1_grants_probe ENGINE=MyISAM",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, mysql_async::Error::Server(ref server) if server.code == 1205));
    session.rollback_transaction(&tx).await.unwrap();
    assert_eq!(fixture.read(table).await, ORIGINAL);
}
