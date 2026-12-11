//! SQLite 驱动：每会话一个阻塞线程（actor）持有连接与游标。
//!
//! 设计依据见 `docs/decisions/0009-sqlite-driver.md`：
//!
//! - `rusqlite` 是同步库，不能在 Tokio worker 上直接执行；
//! - `Statement` 借用 `Connection`，游标需要跨多次 gRPC 调用存活，
//!   因此由专用线程在 `serve_query` 的内层循环中持有语句与 Rows；
//! - 已实现：连接、只读模式、单语句执行、多语句脚本（#187：引擎切分 + 顺序急执行 +
//!   结果集缓冲，遇错即停不隐式回滚，见 `sql.rs` 与 `serve_script`）、语句摘要、
//!   分批拉取、取消（`InterruptHandle`，幂等）、关闭、显式事务
//!   （`BEGIN`/`COMMIT`/`ROLLBACK`，ADR 0017 §3）、
//!   元数据（表/视图列表、列、主键、DDL；`sqlite_master` + `pragma_table_info`）。
//!
//! 事务语义（见 `session.rs` 的 `begin_transaction` / `commit_transaction` /
//! `rollback_transaction`）：一个会话最多一个打开事务；只读事务用连接级
//! `PRAGMA query_only` 拒绝写入；SQLite 自动回滚后进入失败态，只允许回滚；
//! 重复提交/回滚与未知事务 ID 幂等成功。

#![warn(missing_docs)]

mod ddl;
mod driver;
mod error;
mod file_identity;
mod metadata;
mod schema;
mod session;
mod sql;
mod table_action;
mod table_data;

pub use driver::SqliteDriver;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sqarvo_common::{ErrorCategory, ErrorCode, QueryId};
    use sqarvo_driver_api::{
        ConnectionParams, Driver, DriverSession, ExecuteRequest, TlsMode, Value,
    };

    use super::*;
    use error::{SQLITE_OPEN_FAILED, SQLITE_READ_ONLY};

    fn params_for(path: &std::path::Path, read_only: bool) -> ConnectionParams {
        let mut properties = BTreeMap::new();
        if read_only {
            properties.insert("read_only".to_owned(), "true".to_owned());
        }
        ConnectionParams {
            driver_id: "sqlite".parse().unwrap(),
            host: path.display().to_string(),
            port: 0,
            database: None,
            username: None,
            credential_ref: None,
            tls: TlsMode::Unspecified,
            tls_server_name: None,
            properties,
        }
    }

    /// v0.2.2（#82）：catalog 层（main / temp / ATTACH）可浏览；没有 schema 层。
    #[test]
    fn descriptor_declares_catalogs_but_not_schemas() {
        let driver = SqliteDriver::new();
        let capabilities = driver.descriptor().capabilities;
        assert!(capabilities.catalogs);
        assert!(capabilities.names().contains(&"catalogs"));
        assert!(!capabilities.schemas, "SQLite 没有 schema 层级，不得声明");
    }

    fn request(query_id: QueryId, sql: &str, max_rows: Option<u32>) -> ExecuteRequest {
        ExecuteRequest {
            query_id,
            sql: sql.to_owned(),
            max_rows,
            timeout: None,
        }
    }

    fn int_at(row: &sqarvo_driver_api::Row, index: usize) -> i64 {
        match &row[index].value {
            Value::Int(value) => *value,
            other => panic!("期望 INTEGER，实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn connect_close_and_reject_after_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");

        let session = session::SqliteSession::connect(path.display().to_string(), false)
            .await
            .unwrap();
        let id = session.session_id();
        assert_eq!(id, session.session_id());
        assert!(path.exists());

        session.close().await.unwrap();
        session.close().await.unwrap();
        let error = session
            .execute(request(QueryId::new(), "SELECT 1", None))
            .await
            .unwrap_err();
        assert_eq!(error.code(), error::SESSION_CLOSED);
    }

    #[tokio::test]
    async fn existing_only_rejects_missing_and_non_sqlite_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.db");
        let mut params = params_for(&path, false);
        params
            .properties
            .insert("existing_only".into(), "true".into());
        let driver = SqliteDriver::new();

        assert!(driver.test_connection(&params, None).await.is_err());
        assert!(driver.connect(&params, None).await.is_err());
        assert!(!path.exists());

        std::fs::write(&path, b"not a SQLite database").unwrap();
        assert!(driver.test_connection(&params, None).await.is_err());
        assert!(driver.connect(&params, None).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not a SQLite database");

        std::fs::remove_file(&path).unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch("CREATE TABLE sample (id INTEGER)")
            .unwrap();
        drop(connection);
        assert!(
            driver
                .test_connection(&params, None)
                .await
                .unwrap()
                .reachable
        );
        driver
            .connect(&params, None)
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn selected_file_identity_rejects_replacement_between_test_and_connect() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("selected.db");
        let replacement = dir.path().join("replacement.db");
        for path in [&path, &replacement] {
            rusqlite::Connection::open(path)
                .unwrap()
                .execute_batch("CREATE TABLE sample (id INTEGER)")
                .unwrap();
        }

        let pinned = std::fs::File::open(&path).unwrap();
        let metadata = pinned.metadata().unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let mut params = params_for(&path, false);
        params
            .properties
            .insert("existing_only".into(), "true".into());
        params
            .properties
            .insert("file_identity".into(), identity.clone());
        let driver = SqliteDriver::new();
        assert!(
            driver
                .test_connection(&params, None)
                .await
                .unwrap()
                .reachable
        );

        let other_vfs = rusqlite::Connection::open_with_flags_and_vfs(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            "unix-none",
        )
        .unwrap();
        let error = crate::file_identity::FileIdentity::parse(&identity)
            .unwrap()
            .verify_connection(&other_vfs)
            .unwrap_err();
        assert_eq!(error.code(), error::SQLITE_IDENTITY_UNAVAILABLE);
        drop(other_vfs);

        // Exercise the actual SQLite handle even when the stored path still points at the
        // original: a different open descriptor cannot prove this expected identity.
        let other = rusqlite::Connection::open(&replacement).unwrap();
        let error = crate::file_identity::FileIdentity::parse(&identity)
            .unwrap()
            .verify_connection(&other)
            .unwrap_err();
        assert_eq!(error.code(), error::SQLITE_FILE_CHANGED);
        drop(other);

        std::fs::rename(&path, dir.path().join("original.db")).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let Err(error) = driver.connect(&params, None).await else {
            panic!("a replacement must not establish a session");
        };
        assert_eq!(error.code(), error::SQLITE_FILE_CHANGED);
        drop(pinned);
    }

    #[tokio::test]
    async fn shared_memory_uri_does_not_match_a_disk_identity() {
        let driver = SqliteDriver::new();
        let mut params = params_for(std::path::Path::new(":memory:"), false);
        params
            .properties
            .insert("existing_only".into(), "true".into());
        params
            .properties
            .insert("file_identity".into(), "1:2".into());

        for uri in [
            "file::memory:?cache=shared",
            "file:identity-probe?mode=memory&cache=shared",
            "file:identity-probe?%6dode=mem%6fry&cache=shared",
        ] {
            params.host = uri.into();
            let error = driver.test_connection(&params, None).await.unwrap_err();
            assert_eq!(error.code(), error::SQLITE_FILE_CHANGED, "{uri}");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn identity_probe_matches_create_mode_without_creating_missing_file() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a b.db");
        let pinned = rusqlite::Connection::open(&path).unwrap();
        pinned
            .execute_batch("CREATE TABLE sample (id INTEGER)")
            .unwrap();
        let metadata = path.metadata().unwrap();
        let mut params = params_for(&path, false);
        params
            .properties
            .insert("existing_only".into(), "true".into());
        params.properties.insert(
            "file_identity".into(),
            format!("{}:{}", metadata.dev(), metadata.ino()),
        );
        let driver = SqliteDriver::new();
        params.host = format!(
            "file:{}/a%20b.db?cache=private&%6dode=r%77c",
            dir.path().display()
        );
        assert!(
            driver
                .test_connection(&params, None)
                .await
                .unwrap()
                .reachable
        );

        params.host = format!(
            "file:{}/a%20b.db?mode=ro&vfs=unix-none",
            dir.path().display()
        );
        assert!(
            driver
                .test_connection(&params, None)
                .await
                .unwrap()
                .reachable
        );

        params.host = format!("file:{}/a%20b.db?mode=ro&vfs=memdb", dir.path().display());
        let error = driver.test_connection(&params, None).await.unwrap_err();
        assert_eq!(error.code(), error::SQLITE_IDENTITY_UNAVAILABLE);

        let other_path = dir.path().join("other.db");
        let other = rusqlite::Connection::open(&other_path).unwrap();
        other
            .execute_batch("CREATE TABLE sample (id INTEGER)")
            .unwrap();
        params.host = format!("file:{}?mode=ro&vfs=unix-none", other_path.display());
        let error = driver.test_connection(&params, None).await.unwrap_err();
        assert_eq!(error.code(), error::SQLITE_FILE_CHANGED);

        let missing = dir.path().join("absent.db");
        params.host = format!("file:{}?mode=rwc&vfs=unix-none", missing.display());
        assert!(driver.test_connection(&params, None).await.is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn ordinary_sqlite_connections_have_no_file_diagnostic_functions() {
        let connection = session::open_connection(":memory:", false).unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT count(*) FROM pragma_function_list
             WHERE name IN ('sqlite_filestat', 'sqlite_walstat')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn read_only_session_rejects_writes_and_allows_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("readonly.db");
        let connection = session::open_connection(&path.display().to_string(), false).unwrap();
        connection
            .execute_batch("CREATE TABLE t(v INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(connection);

        let session = session::SqliteSession::connect(path.display().to_string(), true)
            .await
            .unwrap();
        assert!(
            session
                .execute(request(QueryId::new(), "SELECT v FROM t", None))
                .await
                .is_ok()
        );

        let error = session
            .execute(request(QueryId::new(), "INSERT INTO t VALUES (2)", None))
            .await
            .unwrap_err();
        assert_eq!(error.code(), SQLITE_READ_ONLY);
        assert_eq!(error.category(), ErrorCategory::FailedPrecondition);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn read_only_missing_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.db");
        let driver = SqliteDriver::new();
        let error = driver
            .connect(&params_for(&path, true), None)
            .await
            .err()
            .expect("只读打开不存在的文件必须失败");
        assert_eq!(error.code(), SQLITE_OPEN_FAILED);
        assert!(!path.exists(), "只读打开不得创建数据库文件");
    }

    #[tokio::test]
    async fn connection_params_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("params.db");
        let driver = SqliteDriver::new();

        let mut params = params_for(&path, false);
        params.port = 5432;
        let error = driver
            .connect(&params, None)
            .await
            .err()
            .expect("端口必须被拒绝");
        assert_eq!(error.category(), ErrorCategory::InvalidArgument);

        let mut params = params_for(&path, false);
        params.username = Some("root".to_owned());
        assert!(driver.connect(&params, None).await.is_err());

        let mut params = params_for(&path, false);
        params.tls = TlsMode::Required;
        assert!(driver.connect(&params, None).await.is_err());

        let mut params = params_for(&path, false);
        params
            .properties
            .insert("unknown".to_owned(), "1".to_owned());
        assert!(driver.connect(&params, None).await.is_err());
    }

    #[tokio::test]
    async fn test_connection_reports_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ping.db");
        let driver = SqliteDriver::new();
        let report = driver
            .test_connection(&params_for(&path, false), None)
            .await
            .unwrap();
        assert!(report.reachable);
        assert!(report.server_version.is_some());
        assert_eq!(report.warnings, Vec::new());
    }

    #[tokio::test]
    async fn execute_reports_rows_affected_and_executes_multiple_statements() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("execute.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        let created = session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        assert!(!created.statements[0].has_result_set);
        assert_eq!(created.statements[0].rows_affected, Some(0));

        let inserted = session
            .execute(request(
                QueryId::new(),
                "INSERT INTO t(v) VALUES (1),(2),(3)",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(inserted.statements[0].rows_affected, Some(3));

        // #187：多语句不再拒绝——全量摘要 + 第一个结果集的首批 + 逐语句 fetch。
        let query_id = QueryId::new();
        let script = session
            .execute(request(query_id, "SELECT 1; SELECT 2", None))
            .await
            .unwrap();
        assert_eq!(script.statements.len(), 2);
        assert!(script.statements.iter().all(|s| s.has_result_set));
        let first = script.first_batch.as_ref().unwrap();
        assert_eq!(first.statement_index, 0);
        assert_eq!(first.rows.len(), 1);
        assert!(!first.has_more);
        let second = session.fetch(&query_id, 1, None, 10).await.unwrap();
        assert_eq!(second.statement_index, 1);
        assert_eq!(second.rows.len(), 1);
        assert!(!second.has_more);
    }

    #[tokio::test]
    async fn select_returns_columns_and_batches_with_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("select.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "INSERT INTO t(v) VALUES (1),(2),(3),(4),(5)",
                None,
            ))
            .await
            .unwrap();

        let query_id = QueryId::new();
        let start = session
            .execute(request(query_id, "SELECT v FROM t ORDER BY v", Some(2)))
            .await
            .unwrap();

        let summary = &start.statements[0];
        assert!(summary.has_result_set);
        assert_eq!(summary.columns.len(), 1);
        assert_eq!(summary.columns[0].name, "v");
        assert_eq!(
            summary.columns[0].original_type_name.as_deref(),
            Some("INTEGER")
        );
        assert_eq!(summary.columns[0].column_type.kind_name(), "integer");

        let first = start.first_batch.expect("SELECT 应有首批数据");
        assert_eq!(first.rows.len(), 2);
        assert!(first.has_more);
        let cursor = first.next_cursor.clone().expect("应返回游标");

        let second = session.fetch(&query_id, 0, Some(&cursor), 2).await.unwrap();
        assert_eq!(second.rows.len(), 2);
        assert!(second.has_more);
        let cursor = second.next_cursor.clone().expect("应返回游标");

        let third = session.fetch(&query_id, 0, Some(&cursor), 2).await.unwrap();
        assert_eq!(third.rows.len(), 1);
        assert!(!third.has_more);
        assert!(third.next_cursor.is_none());

        let values: Vec<i64> = [first.rows, second.rows, third.rows]
            .concat()
            .iter()
            .map(|row| int_at(row, 0))
            .collect();
        assert_eq!(values, vec![1, 2, 3, 4, 5]);

        let error = session.fetch(&query_id, 0, None, 2).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_NOT_FOUND);
    }

    #[tokio::test]
    async fn null_is_distinct_from_empty_text() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("nulls.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v TEXT)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "INSERT INTO t(v) VALUES (NULL),(''),('x')",
                None,
            ))
            .await
            .unwrap();

        let start = session
            .execute(request(
                QueryId::new(),
                "SELECT v FROM t ORDER BY rowid",
                None,
            ))
            .await
            .unwrap();
        let batch = start.first_batch.expect("应有结果");
        assert_eq!(batch.rows.len(), 3);
        assert!(batch.rows[0][0].is_null());
        match &batch.rows[1][0].value {
            Value::Text(text) => assert_eq!(text, ""),
            other => panic!("期望空字符串，实际 {other:?}"),
        }
        assert_eq!(batch.rows[2][0].value, Value::Text("x".to_owned()));
    }

    #[tokio::test]
    async fn cancel_interrupts_running_query_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let session = std::sync::Arc::new(
            session::SqliteSession::connect(
                dir.path().join("cancel.db").display().to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        let query_id = QueryId::new();
        let running = {
            let session = std::sync::Arc::clone(&session);
            tokio::spawn(async move {
                // 递归计数在 SQLite 内部循环数百万次，足以在取消前保持运行。
                session
                    .execute(request(
                        query_id,
                        "SELECT count(*) FROM (WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL \
                         SELECT x+1 FROM c WHERE x<20000000) SELECT x FROM c)",
                        None,
                    ))
                    .await
            })
        };

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let first = session.cancel(&query_id).await;
        let second = session.cancel(&query_id).await;
        assert!(first.is_ok(), "首次取消应成功: {first:?}");
        assert!(second.is_ok(), "重复取消应保持幂等: {second:?}");

        let error = running.await.unwrap().expect_err("查询应被取消");
        assert_eq!(error.category(), ErrorCategory::Cancelled);
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
    }

    #[tokio::test]
    async fn close_query_releases_cursor_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("close-query.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "INSERT INTO t(v) VALUES (1),(2),(3)",
                None,
            ))
            .await
            .unwrap();

        let query_id = QueryId::new();
        let start = session
            .execute(request(query_id, "SELECT v FROM t", Some(1)))
            .await
            .unwrap();
        let cursor = start
            .first_batch
            .expect("应有首批")
            .next_cursor
            .expect("应有游标");

        session.close_query(&query_id).await.unwrap();
        session.close_query(&query_id).await.unwrap();

        let error = session
            .fetch(&query_id, 0, Some(&cursor), 1)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_NOT_FOUND);
    }

    #[tokio::test]
    async fn passes_driver_testkit_smoke() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("smoke.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "INSERT INTO t(v) VALUES (1),(2),(3)",
                None,
            ))
            .await
            .unwrap();

        let report = sqarvo_driver_testkit::smoke(&session, "SELECT v FROM t", 2)
            .await
            .unwrap();
        assert_eq!(report.statements, 1);
        assert_eq!(report.rows, 3);
        assert_eq!(report.batches, 2);
    }

    /// testkit 的不变量检查（#24、#187）：SQLite 也必须通过，
    /// 证明这些检查不是「只对 MariaDB 成立」。多语句按能力位分支：
    /// SQLite 声明 `multiple_statements = true`，走顺序执行检查。
    #[tokio::test]
    async fn passes_driver_testkit_invariants() {
        let dir = tempfile::tempdir().unwrap();
        let session = session::SqliteSession::connect(
            dir.path().join("invariants.db").display().to_string(),
            false,
        )
        .await
        .unwrap();

        sqarvo_driver_testkit::cancel_without_active_query_is_idempotent(&session)
            .await
            .unwrap();

        session
            .execute(request(
                QueryId::new(),
                "CREATE TABLE probe_t(x INTEGER)",
                None,
            ))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "INSERT INTO probe_t(x) VALUES (0)",
                None,
            ))
            .await
            .unwrap();
        sqarvo_driver_testkit::multiple_statements_execute_sequentially(
            &session,
            &sqarvo_driver_testkit::MultiStatementFixture {
                script: "SELECT x FROM probe_t; UPDATE probe_t SET x = x; \
                         SELECT x FROM probe_t"
                    .to_owned(),
                statement_count: 3,
                first_result_rows: 1,
                failing_script: "UPDATE probe_t SET x = x + 1; \
                                 SELECT * FROM missing_table_187; \
                                 UPDATE probe_t SET x = x + 1"
                    .to_owned(),
                failed_index: 1,
                probe_sql: "SELECT x FROM probe_t".to_owned(),
                probe_after_script: 0,
                probe_after_failure: 1,
            },
        )
        .await
        .unwrap();

        sqarvo_driver_testkit::oversized_cell_is_truncated(
            &session,
            "SELECT hex(randomblob(40000))",
        )
        .await
        .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<1000) \
                 INSERT INTO t(v) SELECT x FROM c",
                None,
            ))
            .await
            .unwrap();

        sqarvo_driver_testkit::batch_drain_has_no_loss(&session, "SELECT v FROM t ORDER BY v", 300)
            .await
            .unwrap();

        // close 检查会关闭会话，必须放在最后。
        sqarvo_driver_testkit::close_is_idempotent_and_use_after_close_is_rejected(&session)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn batch_size_is_capped_by_driver() {
        let dir = tempfile::tempdir().unwrap();
        let session =
            session::SqliteSession::connect(dir.path().join("cap.db").display().to_string(), false)
                .await
                .unwrap();

        session
            .execute(request(QueryId::new(), "CREATE TABLE t(v INTEGER)", None))
            .await
            .unwrap();
        session
            .execute(request(
                QueryId::new(),
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<6000) \
                 INSERT INTO t(v) SELECT x FROM c",
                None,
            ))
            .await
            .unwrap();

        let start = session
            .execute(request(QueryId::new(), "SELECT v FROM t", Some(10_000)))
            .await
            .unwrap();
        let batch = start.first_batch.expect("应有首批数据");
        assert_eq!(batch.rows.len(), 5_000);
        assert!(batch.has_more);
    }
}

mod query_edit;
