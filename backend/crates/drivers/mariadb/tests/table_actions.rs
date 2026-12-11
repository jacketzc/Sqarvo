//! Exercise native DELETE and TRUNCATE against a disposable loopback MariaDB fixture.

use std::collections::BTreeMap;

use mysql_async::{Conn, OptsBuilder, prelude::Queryable};
use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_driver_api::table_action::{ProtectedEditor, TableAction};
use sqarvo_driver_api::{
    ConnectionParams, Driver, DriverId, DriverSession, ExecuteRequest, IsolationLevel, ObjectKind,
    ObjectRef, QualifiedName, TlsMode, TransactionOptions,
};
use sqarvo_driver_mariadb::MariaDbDriver;

#[tokio::test]
async fn native_actions_preserve_privileges_and_transaction_boundaries() {
    let Ok(port) = std::env::var("SQARVO_V07_MARIADB_PORT") else {
        eprintln!("SKIP: requires SQARVO_V07_MARIADB_PORT for a disposable fixture");
        return;
    };
    let port = port.parse().unwrap();
    let mut observer = Conn::new(
        OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("v07_fixture")),
    )
    .await
    .unwrap();
    seed_native_fixture(&mut observer).await;

    let driver = MariaDbDriver::new();
    let session = driver
        .connect(&fixture_params(port, "v07_fixture"), None)
        .await
        .unwrap();
    let reader = driver
        .connect(&fixture_params(port, "v07_reader"), None)
        .await
        .unwrap();
    let object = |session_id, name: &str| ObjectRef {
        session_id,
        kind: ObjectKind::Table,
        qualified_name: QualifiedName::new(Some("v07_table_actions".into()), None, name),
    };
    let target = object(session.session_id(), "target.dot");
    let table = session.table_data().unwrap();
    let denied = reader.table_data().unwrap();
    for action in [TableAction::Empty, TableAction::Truncate] {
        let error = denied
            .execute_table_action(object(reader.session_id(), "target.dot"), action)
            .await
            .unwrap_err();
        assert_eq!(error.code().as_str(), "mariadb.permission_denied");
        assert!(
            table
                .execute_table_action(object(session.session_id(), "fake_table"), action)
                .await
                .is_err()
        );
    }

    let txn = session
        .begin_transaction(TransactionOptions {
            isolation: IsolationLevel::Unspecified,
            read_only: false,
        })
        .await
        .unwrap();
    let error = table
        .execute_table_action(target.clone(), TableAction::Truncate)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TRANSACTION_ALREADY_ACTIVE);
    session.rollback_transaction(&txn).await.unwrap();

    for (action, expected_audit, next_id) in
        [(TableAction::Empty, 2, 3), (TableAction::Truncate, 2, 1)]
    {
        table
            .execute_table_action(target.clone(), action)
            .await
            .unwrap();
        assert_eq!(
            value(&mut observer, "SELECT COUNT(*) FROM `target.dot`").await,
            0
        );
        assert_eq!(
            value(&mut observer, "SELECT COUNT(*) FROM audit").await,
            expected_audit
        );
        observer
            .query_drop("INSERT INTO `target.dot` VALUES (NULL)")
            .await
            .unwrap();
        assert_eq!(
            value(&mut observer, "SELECT id FROM `target.dot`").await,
            next_id
        );
    }

    verify_guarded_truncate(&mut observer, session.as_ref()).await;
    settlement_regression(&mut observer, session.as_ref(), target.clone()).await;
    verify_existing_lock_and_permissions(&mut observer, port, target).await;
    verify_truncate_lock(&mut observer, port).await;

    reader.close().await.unwrap();
    session.close().await.unwrap();
    observer.disconnect().await.unwrap();
}

async fn verify_guarded_truncate(observer: &mut Conn, session: &dyn DriverSession) {
    for sql in [
        "CREATE TABLE guarded_target (id INT PRIMARY KEY) ENGINE=InnoDB",
        "CREATE TABLE guarded_draft (id INT PRIMARY KEY) ENGINE=InnoDB",
        "INSERT INTO guarded_target VALUES (1)",
        "INSERT INTO guarded_draft VALUES (2)",
        "CREATE TRIGGER guarded_delete AFTER DELETE ON guarded_target FOR EACH ROW DELETE FROM guarded_draft",
    ] {
        observer.query_drop(sql).await.unwrap();
    }
    let qualified = |name: &str| QualifiedName::new(Some("v07_table_actions".into()), None, name);
    let target = ObjectRef {
        session_id: session.session_id(),
        kind: ObjectKind::Table,
        qualified_name: qualified("guarded_target"),
    };
    let original_id = value(observer,
        "SELECT TABLE_ID FROM information_schema.INNODB_SYS_TABLES WHERE NAME = 'v07_table_actions/guarded_draft'").await;
    let protected = |name| ProtectedEditor {
        name: qualified(name),
        query_identity: Some(original_id),
    };
    let provider = session.table_data().unwrap();
    for (action, draft) in [
        (TableAction::Empty, "guarded_draft"),
        (TableAction::Truncate, "GUARDED_TARGET"),
    ] {
        let error = provider
            .execute_guarded_table_action(target.clone(), action, vec![protected(draft)])
            .await
            .unwrap_err();
        assert_eq!(error.code().as_str(), "table_data.action_impact_changed");
    }
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM guarded_target").await,
        1
    );
    provider
        .execute_guarded_table_action(
            target,
            TableAction::Truncate,
            vec![protected("guarded_draft")],
        )
        .await
        .unwrap();
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM guarded_target").await,
        0
    );
    assert_eq!(value(observer, "SELECT id FROM guarded_draft").await, 2);
    observer
        .query_drop("RENAME TABLE guarded_draft TO guarded_renamed")
        .await
        .unwrap();
    let renamed = ObjectRef {
        session_id: session.session_id(),
        kind: ObjectKind::Table,
        qualified_name: qualified("guarded_renamed"),
    };
    let error = provider
        .execute_guarded_table_action(
            renamed,
            TableAction::Truncate,
            vec![protected("guarded_draft")],
        )
        .await
        .unwrap_err();
    assert_eq!(error.code().as_str(), "table_data.action_impact_changed");
    assert_eq!(value(observer, "SELECT id FROM guarded_renamed").await, 2);
}

async fn seed_native_fixture(observer: &mut Conn) {
    for sql in [
        "CREATE DATABASE v07_table_actions",
        "CREATE USER 'v07_reader'@'127.0.0.1'",
        "CREATE USER 'v07_drop_only'@'127.0.0.1'",
        "GRANT SELECT, DROP ON v07_table_actions.* TO 'v07_drop_only'@'127.0.0.1'",
        "GRANT SELECT ON v07_table_actions.* TO 'v07_reader'@'127.0.0.1'",
        "USE v07_table_actions",
        "CREATE TABLE `target.dot` (id INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB",
        "CREATE TABLE audit (id INT) ENGINE=InnoDB",
        "CREATE TRIGGER audit_delete AFTER DELETE ON `target.dot` FOR EACH ROW INSERT INTO audit VALUES(OLD.id)",
        "INSERT INTO `target.dot` VALUES (NULL), (NULL)",
        "CREATE VIEW fake_table AS SELECT id FROM `target.dot`",
    ] {
        observer.query_drop(sql).await.unwrap();
    }
}

async fn verify_existing_lock_and_permissions(
    observer: &mut Conn,
    port: u16,
    mut target: ObjectRef,
) {
    let driver = MariaDbDriver::new();
    let limited = driver
        .connect(&fixture_params(port, "v07_drop_only"), None)
        .await
        .unwrap();
    target.session_id = limited.session_id();
    let rejected = limited
        .table_data()
        .unwrap()
        .execute_table_action(target.clone(), TableAction::Truncate)
        .await
        .unwrap_err();
    assert_eq!(rejected.code().as_str(), "mariadb.permission_denied");
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM `target.dot`").await,
        1
    );
    // Verify the same account really can issue native TRUNCATE on a disposable table.
    observer
        .query_drop("CREATE TABLE native_privilege (id INT) ENGINE=InnoDB")
        .await
        .unwrap();
    session_sql(limited.as_ref(), "TRUNCATE TABLE native_privilege").await;
    limited.close().await.unwrap();

    let owner = driver
        .connect(&fixture_params(port, "v07_fixture"), None)
        .await
        .unwrap();
    target.session_id = owner.session_id();
    session_sql(owner.as_ref(), "SET SESSION innodb_table_locks=0").await;
    let rejected = owner
        .table_data()
        .unwrap()
        .execute_table_action(target.clone(), TableAction::Truncate)
        .await
        .unwrap_err();
    assert_eq!(rejected.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM `target.dot`").await,
        1
    );
    session_sql(owner.as_ref(), "SET SESSION innodb_table_locks=1").await;

    observer
        .query_drop("CREATE TABLE caller_lock (id INT) ENGINE=InnoDB")
        .await
        .unwrap();
    session_sql(owner.as_ref(), "LOCK TABLES caller_lock WRITE").await;
    observer
        .query_drop("SET lock_wait_timeout=1")
        .await
        .unwrap();
    for action in [TableAction::Empty, TableAction::Truncate] {
        let rejected = owner
            .table_data()
            .unwrap()
            .execute_table_action(target.clone(), action)
            .await
            .unwrap_err();
        assert_eq!(
            rejected.code().as_str(),
            "table_data.action_lock_state_unverified"
        );
        let locked = observer
            .query_drop("INSERT INTO caller_lock VALUES (1)")
            .await
            .unwrap_err();
        assert!(matches!(locked, mysql_async::Error::Server(error) if error.code == 1205));
        assert_eq!(
            value(observer, "SELECT COUNT(*) FROM `target.dot`").await,
            1
        );
    }
    session_sql(owner.as_ref(), "UNLOCK TABLES").await;
    observer
        .query_drop("INSERT INTO caller_lock VALUES (2)")
        .await
        .unwrap();
    assert_eq!(value(observer, "SELECT id FROM caller_lock").await, 2);
    owner.close().await.unwrap();
}

async fn verify_truncate_lock(observer: &mut Conn, port: u16) {
    let mut contender = Conn::new(
        OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("v07_fixture"))
            .db_name(Some("v07_table_actions")),
    )
    .await
    .unwrap();
    observer
        .query_drop("CREATE TABLE held (id INT) ENGINE=InnoDB")
        .await
        .unwrap();
    observer
        .query_drop("CREATE TABLE replacement (id INT) ENGINE=InnoDB")
        .await
        .unwrap();
    observer
        .query_drop("INSERT INTO held VALUES (1)")
        .await
        .unwrap();
    observer
        .query_drop("INSERT INTO replacement VALUES (2)")
        .await
        .unwrap();
    observer
        .query_drop("LOCK TABLES held WRITE WAIT 5")
        .await
        .unwrap();
    contender
        .query_drop("SET lock_wait_timeout=1")
        .await
        .unwrap();
    let swap = "RENAME TABLE held TO original, replacement TO held";
    assert!(contender.query_drop(swap).await.is_err());
    observer
        .query_drop("TRUNCATE TABLE held WAIT 5")
        .await
        .unwrap();
    assert!(contender.query_drop(swap).await.is_err());
    observer.query_drop("UNLOCK TABLES").await.unwrap();
    contender.query_drop(swap).await.unwrap();
    assert_eq!(
        value(&mut contender, "SELECT COUNT(*) FROM original").await,
        0
    );
    assert_eq!(value(&mut contender, "SELECT id FROM held").await, 2);
    contender.disconnect().await.unwrap();
}

async fn settlement_regression(
    observer: &mut Conn,
    session: &dyn DriverSession,
    target: ObjectRef,
) {
    for sql in [
        "CREATE TABLE non_atomic (id INT PRIMARY KEY) ENGINE=MyISAM",
        "CREATE TABLE side_effect (id INT) ENGINE=MyISAM",
        "INSERT INTO non_atomic VALUES (1)",
        "CREATE TABLE refuses_delete (id INT PRIMARY KEY) ENGINE=InnoDB",
        "INSERT INTO refuses_delete VALUES (1)",
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON refuses_delete FOR EACH ROW
           BEGIN INSERT INTO side_effect VALUES (OLD.id);
                 SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'synthetic failure';
           END",
    ] {
        observer.query_drop(sql).await.unwrap();
    }
    let table = session.table_data().unwrap();
    for (mode, name, expected_error) in [
        ("CHAIN", "non_atomic", ErrorCode::TABLE_DATA_READ_ONLY),
        ("RELEASE", "refuses_delete", ErrorCode::TRANSACTION_FAILED),
    ] {
        session_sql(session, &format!("SET SESSION completion_type='{mode}'")).await;
        let mut guarded = target.clone();
        guarded.qualified_name.name = name.to_owned();
        let rejected = table
            .execute_table_action(guarded, TableAction::Empty)
            .await
            .unwrap_err();
        assert_eq!(rejected.code(), expected_error);
        // A new action checks native autocommit, so CHAIN/RELEASE cannot
        // silently leave a transaction open or drop the physical session.
        table
            .execute_table_action(target.clone(), TableAction::Empty)
            .await
            .unwrap();
    }
    assert_eq!(value(observer, "SELECT COUNT(*) FROM non_atomic").await, 1);
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM refuses_delete").await,
        1
    );
    assert_eq!(value(observer, "SELECT COUNT(*) FROM side_effect").await, 1);
    observer
        .query_drop("INSERT INTO `target.dot` VALUES (NULL)")
        .await
        .unwrap();
    session_sql(session, "SET SESSION foreign_key_checks=0").await;
    for action in [TableAction::Empty, TableAction::Truncate] {
        let rejected = table
            .execute_table_action(target.clone(), action)
            .await
            .unwrap_err();
        assert_eq!(
            rejected.code().as_str(),
            "table_data.action_foreign_keys_disabled"
        );
    }
    assert_eq!(
        value(observer, "SELECT COUNT(*) FROM `target.dot`").await,
        1
    );
}

async fn session_sql(session: &dyn DriverSession, sql: &str) {
    session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: None,
            timeout: None,
        })
        .await
        .unwrap();
}

async fn value(observer: &mut Conn, statement: &str) -> u64 {
    observer
        .query_first(statement)
        .await
        .unwrap()
        .expect("fixture query has one row")
}

fn fixture_params(port: u16, user: &str) -> ConnectionParams {
    ConnectionParams {
        driver_id: DriverId::new("mariadb").unwrap(),
        host: "127.0.0.1".into(),
        port,
        database: Some("v07_table_actions".into()),
        username: Some(user.into()),
        credential_ref: None,
        tls: TlsMode::Disabled,
        tls_server_name: None,
        properties: BTreeMap::new(),
    }
}

#[tokio::test]
#[ignore = "requires the disposable V07 MariaDB COMMIT acknowledgment proxy"]
async fn whole_table_commit_ack_timeout_retires_native_session() {
    use std::time::{Duration, Instant};

    let port = std::env::var("SQARVO_V07_MARIADB_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let proxy = std::env::var("SQARVO_V07_MARIADB_PROXY_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut observer = Conn::new(
        OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("v07_fixture")),
    )
    .await
    .unwrap();
    for sql in [
        "CREATE DATABASE v07_ack_fixture",
        "CREATE TABLE v07_ack_fixture.held_commit (id INT PRIMARY KEY) ENGINE=InnoDB",
        "INSERT INTO v07_ack_fixture.held_commit VALUES (1)",
    ] {
        observer.query_drop(sql).await.unwrap();
    }
    let mut params = fixture_params(proxy, "v07_fixture");
    params.database = Some("v07_ack_fixture".into());
    let session = MariaDbDriver::new().connect(&params, None).await.unwrap();
    let target = ObjectRef {
        session_id: session.session_id(),
        kind: ObjectKind::Table,
        qualified_name: QualifiedName::new(Some("v07_ack_fixture".into()), None, "held_commit"),
    };
    let table = session.table_data().unwrap();
    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(44),
        table.execute_table_action(target.clone(), TableAction::Empty),
    )
    .await
    .expect("driver's independent action deadline")
    .unwrap_err();
    assert_eq!(error.code().as_str(), "table_data.action_outcome_unknown");
    assert!(started.elapsed() >= Duration::from_secs(39));
    tokio::time::timeout(
        Duration::from_secs(2),
        session.wait_table_snapshot_retired(),
    )
    .await
    .expect("the native actor physically exits after its deadline");
    assert!(
        table
            .execute_table_action(target, TableAction::Empty)
            .await
            .is_err()
    );
    assert_eq!(
        value(
            &mut observer,
            "SELECT COUNT(*) FROM v07_ack_fixture.held_commit"
        )
        .await,
        0
    );
    observer.disconnect().await.unwrap();
}
