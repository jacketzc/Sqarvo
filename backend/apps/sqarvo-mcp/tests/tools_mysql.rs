//! Native MySQL MCP acceptance fixture. Run explicitly against a disposable
//! loopback server using `SQARVO_MCP_MYSQL_URL` and `SQARVO_MCP_MYSQL_VERSION`.

use std::collections::BTreeMap;
use std::sync::Arc;

use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_connection::{SessionHandle, SessionManager};
use sqarvo_driver_api::{ConnectionParams, DriverId, ExecuteRequest, Secret, TlsMode};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{ConnectionProfile, CredentialStore, MemoryCredentialStore};
use sqarvo_mcp::tools::{explain, query, schema};

#[cfg(target_os = "linux")]
mod common;
#[path = "support/profile_access.rs"]
mod profile_access;

fn fixture() -> (ConnectionParams, Secret, String) {
    let url = std::env::var("SQARVO_MCP_MYSQL_URL").expect("disposable MySQL fixture URL");
    let expected = std::env::var("SQARVO_MCP_MYSQL_VERSION").expect("exact MySQL fixture version");
    let (credentials, target) = url
        .strip_prefix("mysql://")
        .and_then(|url| url.rsplit_once('@'))
        .expect("fixture URL must supply credentials and a loopback target");
    let (username, password) = credentials.split_once(':').expect("fixture credentials");
    let (port, database) = target
        .strip_prefix("127.0.0.1:")
        .and_then(|target| target.split_once('/'))
        .expect("fixture must be a disposable loopback database");
    let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
    (
        ConnectionParams {
            driver_id: DriverId::new("mysql").unwrap(),
            host: "127.0.0.1".to_owned(),
            port: port.parse().expect("fixture port"),
            database: Some(database.to_owned()),
            username: Some(username.to_owned()),
            credential_ref: Some(reference),
            tls: TlsMode::Required,
            tls_server_name: None,
            properties: BTreeMap::new(),
        },
        Secret::new(password.to_owned()),
        expected,
    )
}

async fn native_sql(handle: &SessionHandle, sql: String) -> sqarvo_common::Result<()> {
    handle
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql,
            max_rows: Some(1),
            timeout: None,
        })
        .await
        .map(|_| ())
}

#[tokio::test]
#[ignore = "requires a disposable native MySQL 8.0 or 8.4 server and the registered MySQL driver"]
async fn mysql_read_tools_use_protected_native_sessions() {
    let (params, secret, expected) = fixture();
    let profile = "mysql_fixture";
    let database = params.database.clone().unwrap();
    let credentials = Arc::new(MemoryCredentialStore::new());
    credentials
        .set(params.credential_ref.as_deref().unwrap(), &secret)
        .unwrap();
    let registry = Arc::new(DriverRegistry::with_builtin_drivers());
    assert!(
        registry.get(&params.driver_id).is_some(),
        "MySQL driver registration required"
    );
    let sessions = Arc::new(SessionManager::with_credential_store(registry, credentials));
    let config = sqarvo_mcp::config::parse(r#"{"query_limits":{"max_rows":2}}"#)
        .unwrap()
        .validate()
        .unwrap();
    let access = profile_access::service(config, Arc::clone(&sessions));
    access
        .store
        .save(
            ConnectionProfile {
                profile_id: uuid::Uuid::nil(),
                revision: 0,
                name: profile.to_owned(),
                display_name: None,
                params: params.clone(),
                file_path: String::new(),
                last_used: None,
            },
            None,
        )
        .unwrap();

    let writer = sessions.connect_isolated(profile, params).await.unwrap();
    let table = format!("mcp_read_{}", uuid::Uuid::new_v4().simple());
    native_sql(
        &writer,
        format!("CREATE TABLE `{table}` (id INT PRIMARY KEY) ENGINE=InnoDB"),
    )
    .await
    .unwrap();
    let result = check_read_tools(&access, profile, &database, &table, &expected, &writer).await;
    native_sql(&writer, format!("DROP TABLE `{table}`"))
        .await
        .unwrap();
    writer.close().await.unwrap();
    access.close_all().await;
    result.unwrap();
}

async fn check_read_tools(
    access: &sqarvo_mcp::access::AccessService,
    profile: &str,
    database: &str,
    table: &str,
    expected: &str,
    writer: &SessionHandle,
) -> sqarvo_common::Result<()> {
    native_sql(
        writer,
        format!("INSERT INTO `{table}` (id) VALUES (1), (2), (3)"),
    )
    .await?;
    let read = |sql: String| query::ExecuteReadonlyQueryParams {
        connection_alias: profile.to_owned(),
        database: database.to_owned(),
        sql,
    };
    let result =
        query::execute_readonly_query(access, &read("SELECT VERSION()".to_owned())).await?;
    assert_eq!(result.output.rows, vec![vec![serde_json::json!(expected)]]);
    let catalogs = schema::list_databases(
        access,
        &schema::ListDatabasesParams {
            connection_alias: profile.to_owned(),
            page_size: 100,
            page_token: None,
        },
    )
    .await?;
    assert!(catalogs.databases.iter().any(|item| item.name == database));
    let select = format!("SELECT id FROM `{table}` ORDER BY id");
    let result = query::execute_readonly_query(access, &read(select.clone())).await?;
    assert_eq!(result.output.row_count, 2);
    assert_eq!(result.output.truncated_reason, "rows");

    let plan = explain::explain_query(
        access,
        &explain::ExplainQueryParams {
            connection_alias: profile.to_owned(),
            database: database.to_owned(),
            sql: select,
        },
    )
    .await?;
    assert!(
        plan.output
            .columns
            .iter()
            .any(|column| column.name == "select_type")
    );
    let denied = query::execute_readonly_query(
        access,
        &read(format!("SELECT id FROM `{table}` FOR UPDATE")),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::MCP_READONLY_VIOLATION);

    // Deliberately use the guarded physical connection to prove native refusal
    // even though its profile resolves a credential with write privileges.
    let result = access
        .run(profile, |handle| async move {
            native_sql(&handle, format!("UPDATE `{table}` SET id=4 WHERE id=1")).await
        })
        .await;
    let error = result.expect_err("the guarded physical connection must reject a write");
    assert!(
        matches!(
            error.code().as_str(),
            "mysql.read_only_transaction" | "mariadb.read_only_transaction"
        ),
        "unexpected refusal: {}",
        error.code()
    );
    let unchanged = query::execute_readonly_query(
        access,
        &read(format!("SELECT COUNT(*) FROM `{table}` WHERE id=1")),
    )
    .await?;
    assert_eq!(unchanged.output.rows, vec![vec![serde_json::json!(1)]]);
    Ok(())
}

#[cfg(target_os = "linux")]
fn mysql_stdio_config(home: &std::path::Path, database: &str) -> std::path::PathBuf {
    use serde_json::json;
    use sqarvo_local_store::{
        AppPaths, McpAccessPolicy, ProfileStore, open_default_credential_store,
    };

    let store = ProfileStore::new(&AppPaths::from_roots(
        home.join("config/sqarvo"),
        home.join("data/sqarvo"),
        home.join("run"),
    ));
    let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
    open_default_credential_store()
        .set(
            &reference,
            &Secret::new(std::env::var("SQARVO_MCP_MYSQL_WRITER_PASSWORD").unwrap()),
        )
        .unwrap();
    let profile = store
        .save(
            ConnectionProfile {
                profile_id: uuid::Uuid::nil(),
                revision: 0,
                name: "fixture".into(),
                file_path: String::new(),
                display_name: None,
                last_used: None,
                params: ConnectionParams {
                    driver_id: DriverId::new("mysql").unwrap(),
                    host: "127.0.0.1".into(),
                    port: std::env::var("SQARVO_MCP_MYSQL_WRITER_PORT")
                        .unwrap()
                        .parse()
                        .unwrap(),
                    database: Some(database.to_owned()),
                    username: Some("d02_mcp_writer".into()),
                    credential_ref: Some(reference),
                    tls: TlsMode::Required,
                    tls_server_name: None,
                    properties: BTreeMap::new(),
                },
            },
            None,
        )
        .unwrap();
    store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only: false,
        })
        .unwrap();
    common::write_config(
        home,
        &json!({
            "mysql_write_profiles": {profile.profile_id.to_string(): profile.revision},
            "query_limits": {"max_concurrency": 2},
        }),
    )
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the disposable MySQL writer and a private Secret Service bus"]
fn mysql_explicit_write_transaction_over_stdio() {
    use serde_json::{Value, json};

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let database = "d02_mcp_writes";
    let config = mysql_stdio_config(home, database);
    let mut server = common::Server::spawn(&config, home);
    common::handshake(&mut server, "2025-11-25", "2025-11-25", 1);
    let mut request_id = 1;
    let mut call = |tool, args: Value, failure| {
        request_id += 1;
        let response = common::call_tool(&mut server, request_id, tool, args, None);
        common::assert_call_result(&response, failure)["structuredContent"].clone()
    };
    let begin = json!({"connection_alias":"fixture","database":database});
    let read = json!({"connection_alias":"fixture","database":database,"sql":"SELECT id, qty FROM orders ORDER BY id"});
    let expected = std::env::var("SQARVO_MCP_MYSQL_VERSION").unwrap();
    assert_eq!(
        call(
            "execute_readonly_query",
            json!({"connection_alias":"fixture","database":database,"sql":"SELECT VERSION()"}),
            false
        )["rows"],
        json!([[expected]])
    );
    for commit in [false, true] {
        let started = call("begin_transaction", begin.clone(), false);
        assert_eq!(started["isolation_level"], "serializable");
        assert!(started.get("schema").is_none());
        let tx = started["transaction_id"].clone();
        let insert = json!({"transaction_id":tx,"operation_id":"insert-3","operation":"insert","table":"orders","rows":[{"id":3,"qty":4}]});
        assert_eq!(
            call("execute_in_transaction", insert, false)["affected_rows"],
            1
        );
        assert_eq!(
            call("execute_readonly_query", read.clone(), false)["rows"],
            json!([[99, 7]])
        );
        let terminal = if commit {
            "commit_transaction"
        } else {
            "rollback_transaction"
        };
        let expected = if commit { "committed" } else { "rolled_back" };
        assert_eq!(
            call(terminal, json!({"transaction_id":tx}), false)["state"],
            expected
        );
    }
    assert_eq!(
        call("execute_readonly_query", read.clone(), false)["rows"],
        json!([[3, 4], [99, 7]])
    );
    let delete = json!({"connection_alias":"fixture","database":database,"table":"orders","conditions":[{"column":"id","operator":"eq","value":3}]});
    assert_eq!(call("delete_rows", delete, false)["affected_rows"], 1);
    assert_eq!(
        call("execute_readonly_query", read, false)["rows"],
        json!([[99, 7]])
    );
    server.close_stdin();
    let result = server.wait();
    assert!(result.status.success());
    result.assert_protocol_purity();
}

#[cfg(target_os = "linux")]
fn ddl_stdio(
    params: ConnectionParams,
    secret: &Secret,
    home: &std::path::Path,
) -> (common::Server, sqarvo_local_store::ProfileStore) {
    use sqarvo_local_store::{
        AppPaths, McpAccessPolicy, ProfileStore, open_default_credential_store,
    };

    open_default_credential_store()
        .set(params.credential_ref.as_deref().unwrap(), secret)
        .unwrap();
    let store = ProfileStore::new(&AppPaths::from_roots(
        home.join("config/sqarvo"),
        home.join("data/sqarvo"),
        home.join("run"),
    ));
    store
        .save(
            ConnectionProfile {
                profile_id: uuid::Uuid::nil(),
                revision: 0,
                name: "ddl".into(),
                file_path: String::new(),
                display_name: None,
                last_used: None,
                params,
            },
            None,
        )
        .unwrap();
    store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only: false,
        })
        .unwrap();
    let config = common::write_config(home, &serde_json::json!({}));
    let mut server = common::Server::spawn(&config, home);
    common::handshake(&mut server, "2025-11-25", "2025-11-25", 1);
    (server, store)
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable MySQL DDL fixture and a private Secret Service bus"]
#[allow(clippy::too_many_lines)] // Keep receipts and authorization changes in one stdio session.
fn mysql_managed_ddl_uses_native_typed_structure() {
    use serde_json::{Value, json};
    use sqarvo_local_store::McpAccessPolicy;

    let (params, secret, expected_version) = fixture();
    let database = params.database.clone().unwrap();
    assert_eq!(database, "main");
    let directory = tempfile::tempdir().unwrap();
    let (mut server, store) = ddl_stdio(params, &secret, directory.path());
    let mut request_id = 1;
    let mut call = |tool: &str, args: Value, failure| {
        request_id += 1;
        let response = common::call_tool(&mut server, request_id, tool, args, None);
        common::assert_call_result(&response, failure)["structuredContent"].clone()
    };
    let read = |sql: String| json!({"connection_alias":"ddl","database":database,"sql":sql});
    assert_eq!(
        call(
            "execute_readonly_query",
            read("SELECT VERSION()".to_owned()),
            false
        )["rows"],
        json!([[expected_version]])
    );
    let table = format!("receipt_{}", uuid::Uuid::new_v4().simple());
    for (tool, arguments, expected_sql) in [
        (
            "create_table",
            json!({"columns":[{"name":"id","type":"integer","primary_key":true}]}),
            "CREATE TABLE",
        ),
        (
            "alter_table",
            json!({"action":"add_column","column":{"name":"tag","type":"integer","nullable":true}}),
            "ALTER TABLE",
        ),
        (
            "create_index",
            json!({"index":"ix_tag","columns":["tag"]}),
            "CREATE INDEX",
        ),
    ] {
        let mut args = json!({"connection_alias":"ddl","database":database,"table":table});
        args.as_object_mut()
            .unwrap()
            .extend(arguments.as_object().unwrap().clone());
        let preview = call(
            "preview_schema_change",
            json!({"operation":tool,"arguments":args}),
            false,
        );
        assert_eq!(preview["can_execute"], true, "{preview}");
        assert_eq!(preview["implicit_commit"], true);
        assert_eq!(preview["generated_sql_redacted"], true);
        assert!(
            preview["generated_sql"]
                .as_str()
                .unwrap()
                .contains(expected_sql)
        );
        args["operation_id"] = json!(common::ddl_operation_id());
        let applied = call(tool, args.clone(), false);
        assert_eq!(applied["effect"], "applied");
        assert!(
            applied["warnings"]
                .as_array()
                .unwrap()
                .contains(&json!("implicit_commit"))
        );
        assert!(
            !applied["warnings"]
                .as_array()
                .unwrap()
                .contains(&json!("sqlite_declared_types_use_affinity"))
        );
        let replay = call(tool, args, false);
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["warnings"], applied["warnings"]);
    }
    let conflict = call(
        "create_table",
        json!({
            "connection_alias": "ddl",
            "database": database,
            "table": table,
            "columns": [{"name": "replacement", "type": "integer"}],
            "operation_id": common::ddl_operation_id(),
        }),
        true,
    );
    assert_eq!(conflict["effect"], "none");
    assert_eq!(conflict["state"], "not_started");
    let refused = call(
        "drop_table",
        json!({
            "connection_alias": "ddl",
            "database": database,
            "table": table,
            "operation_id": common::ddl_operation_id(),
        }),
        true,
    );
    assert_eq!(refused["effect"], "none");
    assert_eq!(refused["state"], "not_started");
    let columns = call(
        "execute_readonly_query",
        read(format!(
            "SELECT COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = '{database}' AND TABLE_NAME = '{table}' AND INDEX_NAME = 'ix_tag'"
        )),
        false,
    );
    assert_eq!(columns["rows"], json!([["tag"]]));
    assert_mysql_schema_lock_refuses_index(&database, &table, &mut call);
    store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only: true,
        })
        .unwrap();
    let preview = call(
        "preview_schema_change",
        json!({
            "operation": "create_index",
            "arguments": {
                "connection_alias": "ddl",
                "database": database,
                "table": table,
                "index": "ix_readonly",
                "columns": ["tag"],
            }
        }),
        false,
    );
    assert_eq!(preview["can_execute"], false);
    assert_eq!(preview["blockers"], json!(["read_only"]));
    server.close_stdin();
    let outcome = server.wait();
    assert!(outcome.status.success());
    outcome.assert_protocol_purity();
}

#[cfg(target_os = "linux")]
fn assert_mysql_schema_lock_refuses_index(
    database: &str,
    table: &str,
    mut call: impl FnMut(&str, serde_json::Value, bool) -> serde_json::Value,
) {
    use serde_json::json;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (params, secret, _) = fixture();
    let registry = DriverRegistry::with_builtin_drivers();
    let driver = registry.get(&params.driver_id).unwrap();
    let locked = runtime
        .block_on(driver.connect(&params, Some(&secret)))
        .unwrap();
    let run = |sql| {
        runtime
            .block_on(locked.execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql,
                max_rows: Some(1),
                timeout: None,
            }))
            .unwrap();
    };
    run(format!("LOCK TABLES `{database}`.`{table}` READ"));
    let args = json!({
        "connection_alias":"ddl", "database":database, "table":table,
        "index":"ix_lock_rejected", "columns":["tag"],
        "operation_id":common::ddl_operation_id(),
    });
    let refusal = call("create_index", args.clone(), true);
    run("UNLOCK TABLES".to_owned());
    assert_eq!(refusal["state"], "failed");
    assert_eq!(refusal["effect"], "none");
    let replay = call("create_index", args, true);
    assert_eq!(replay["replayed"], true);
    let sql = format!(
        "SELECT STATISTICS.INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = '{database}' AND TABLE_NAME = '{table}' AND INDEX_NAME = 'ix_lock_rejected'"
    );
    let result = call(
        "execute_readonly_query",
        json!({
            "connection_alias":"ddl", "database":database, "sql": sql
        }),
        false,
    );
    assert_eq!(result["rows"], json!([]));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a dedicated MySQL proxy that drops a synthetic CREATE reply"]
fn mysql_ddl_lost_reply_cannot_be_redispatched() {
    use serde_json::{Value, json};

    let (mut params, secret, expected_version) = fixture();
    let database = params.database.clone().unwrap();
    assert_eq!(database, "d02_mcp_ddl_fault");
    assert_eq!(params.username.as_deref(), Some("d02_ddl_fault_fixture"));
    params.tls = TlsMode::Disabled;
    let directory = tempfile::tempdir().unwrap();
    let (mut server, _) = ddl_stdio(params, &secret, directory.path());
    let mut request_id = 1;
    let mut call = |tool, args: Value, failure| {
        request_id += 1;
        let response = common::call_tool(&mut server, request_id, tool, args, None);
        common::assert_call_result(&response, failure)["structuredContent"].clone()
    };
    let read = |sql| json!({"connection_alias": "ddl", "database": database, "sql": sql});
    assert_eq!(
        call("execute_readonly_query", read("SELECT VERSION()"), false)["rows"],
        json!([[expected_version]])
    );
    let args = json!({
        "connection_alias": "ddl",
        "database": database,
        "table": "ddl_ack_unknown",
        "operation_id": common::ddl_operation_id(),
        "columns": [{"name":"id", "type":"integer", "primary_key":true}],
    });
    let unknown = call("create_table", args.clone(), true);
    assert_eq!(unknown["state"], "outcome_unknown");
    assert_eq!(unknown["effect"], "unknown");
    let repeated = call("create_table", args.clone(), true);
    assert_eq!(repeated["state"], "outcome_unknown");
    assert_eq!(repeated["replayed"], true);

    let mut new = args;
    new["operation_id"] = json!(common::ddl_operation_id());
    new["table"] = json!("must_never_create");
    let blocked = call("create_table", new, true);
    assert_eq!(blocked["error"]["code"], "mcp.ddl_unresolved");
    assert_eq!(
        call(
            "execute_readonly_query",
            read(
                "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'd02_mcp_ddl_fault' ORDER BY TABLE_NAME"
            ),
            false,
        )["rows"],
        json!([["ddl_ack_unknown"]])
    );
    server.close_stdin();
    server.wait().assert_protocol_purity();
}
