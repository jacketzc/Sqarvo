//! Stdio acceptance against disposable PostgreSQL 16 or 18 TLS databases.
//!
//! Apply `fixtures/postgresql_mcp_read.sql` with psql in both databases. Export
//! `SQARVO_MCP_PG_PORT`, `SQARVO_MCP_PG_DATABASE`, `SQARVO_MCP_PG_OTHER_DATABASE`,
//! `SQARVO_MCP_PG_TLS_NAME`, `SQARVO_MCP_PG_CA` and `SQARVO_MCP_PG_MAJOR`.
//! Use the fixture logins from the SQL file. When the fixture authenticates
//! with passwords, set `SQARVO_MCP_PG_READER_CREDENTIAL_REF` and
//! `SQARVO_MCP_PG_OWNER_CREDENTIAL_REF` to temporary system keyring references.
//! Run `cargo test -p sqarvo-mcp --test tools_postgresql -- --ignored --nocapture`.

#![cfg(target_os = "linux")]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio as ProcessStdio};
use std::time::{Duration, Instant};

use common::{Server, assert_call_result, call_tool, enable_access, handshake, manage_access};
use serde_json::{Value, json};

const QUERY: &str = "execute_readonly_query";
const EXPLAIN: &str = "explain_query";
const SESSION_INFO: &str = "SELECT pid, version_number, read_only, standard_strings, row_security FROM mcp_fixture.session_info";

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing fixture variable {name}"))
}

struct Stdio {
    server: Server,
    id: u64,
}

impl Stdio {
    fn start(config: &std::path::Path, home: &std::path::Path) -> Self {
        let mut server = Server::spawn(config, home);
        handshake(&mut server, "2025-11-25", "2025-11-25", 1);
        Self { server, id: 1 }
    }

    fn call(&mut self, tool: &str, arguments: Value, failure: bool) -> Value {
        self.id += 1;
        let response = call_tool(&mut self.server, self.id, tool, arguments, None);
        assert_call_result(&response, failure)["structuredContent"].clone()
    }

    fn query(
        &mut self,
        tool: &str,
        alias: &str,
        database: &str,
        sql: &str,
        failure: bool,
    ) -> Value {
        self.call(
            tool,
            json!({"connection_alias":alias,"database":database,"sql":sql}),
            failure,
        )
    }

    fn reader(&mut self, sql: &str) -> Value {
        self.query(QUERY, "reader", "", sql, false)
    }

    fn close(mut self) {
        self.server.close_stdin();
        let outcome = self.server.wait();
        assert!(outcome.status.success());
        outcome.assert_protocol_purity();
    }
}

fn verify_reads(stdio: &mut Stdio, database: &str, alternate: &str, major: i64) {
    let first = stdio.reader(SESSION_INFO);
    let row = first["rows"][0].as_array().unwrap();
    assert_eq!(row[1].as_i64().unwrap() / 10000, major);
    assert_eq!(&row[2..], &[json!(true), json!(true), json!(true)]);
    let pid = row[0].clone();
    assert!(pid.as_i64().is_some_and(|pid| pid > 0));
    assert_eq!(
        stdio.query(
            QUERY,
            "reader",
            database,
            "SELECT current_database()",
            false
        )["rows"],
        json!([[database]])
    );
    assert_eq!(
        stdio.query(
            QUERY,
            "reader",
            alternate,
            "SELECT current_database(), pid FROM mcp_fixture.session_info",
            false,
        )["rows"][0][0],
        alternate
    );
    assert_eq!(stdio.reader(SESSION_INFO)["rows"][0][0], pid);
    assert_eq!(
        stdio.query(
            QUERY,
            "reader",
            "sqarvo_missing_fixture_db",
            "SELECT 1",
            true
        )["error"]["code"],
        "postgresql.database_not_found"
    );
    // Independent UNION ALL arms keep this plan multi-line even for a tiny fixture.
    let plan = stdio.query(
        EXPLAIN,
        "reader",
        alternate,
        "SELECT 1 AS id UNION ALL SELECT 2 UNION ALL SELECT 3 ORDER BY id",
        false,
    );
    assert_eq!(plan["columns"][0]["name"], "QUERY PLAN");
    assert_eq!(plan["row_count"], 2);
    assert_eq!(plan["truncated_reason"], "rows");

    assert_eq!(
        stdio.reader("SELECT count(*) FROM mcp_fixture.samples")["rows"],
        json!([[3]])
    );
    let rows = stdio.reader("SELECT id FROM mcp_fixture.samples ORDER BY id");
    assert_eq!(rows["rows"], json!([[1], [2]]));
    assert_eq!(rows["truncated_reason"], "rows");
    let bytes = stdio.reader("SELECT payload FROM mcp_fixture.samples ORDER BY id");
    assert_eq!(bytes["row_count"], 1);
    assert_eq!(bytes["truncated_reason"], "bytes");
    assert!(serde_json::to_vec(&bytes).unwrap().len() <= 1024);
}

fn verify_rejections(stdio: &mut Stdio) {
    for sql in [
        "SELECT id FROM mcp_fixture.samples FOR UPDATE",
        "WITH c AS (DELETE FROM mcp_fixture.samples RETURNING id) SELECT * FROM c",
        "SELECT pg_catalog.set_config('row_security', 'off', false)",
        "EXPLAIN ANALYZE SELECT 1",
        "VALUES (1)",
    ] {
        for tool in [QUERY, EXPLAIN] {
            let denied = stdio.query(tool, "reader", "", sql, true);
            assert_eq!(denied["error"]["code"], "mcp.readonly_violation", "{sql}");
        }
    }
    for tool in [QUERY, EXPLAIN] {
        assert_eq!(
            stdio.query(tool, "owner", "", "SELECT 1", true)["error"]["code"],
            "mcp.connection_denied"
        );
    }
}

fn verify_other_entries_are_closed(stdio: &mut Stdio, database: &str) {
    for (tool, args) in [
        (
            "get_table_sample",
            json!({ "connection_alias":"reader", "database":database, "table":"samples" }),
        ),
        (
            "insert_rows",
            json!({ "connection_alias":"reader", "database":database, "table":"samples", "rows":[{"id":5}] }),
        ),
        (
            "begin_transaction",
            json!({ "connection_alias":"reader", "database":database }),
        ),
        (
            "drop_table",
            json!({ "connection_alias":"reader", "database":database, "table":"samples", "operation_id":"018f0000-0000-7000-8000-000000000001" }),
        ),
    ] {
        let denied = stdio.call(tool, args, true);
        assert_eq!(
            denied["error"]["code"], "capability.unsupported",
            "{tool}: {denied}"
        );
    }
    let database = sqarvo_mcp::resources::encode_segment(database);
    for suffix in ["overview", "schema", "tables/samples"] {
        stdio.id += 1;
        let response = stdio.server.request(
            stdio.id,
            "resources/read",
            json!({
                "uri":format!("database://reader/{database}/{suffix}"),
            }),
        );
        assert_eq!(
            response["error"]["data"]["error"]["code"], "capability.unsupported",
            "{response}"
        );
    }
}

#[test]
fn postgres_metadata_requires_scope_and_keeps_unrelated_entries_closed_before_dialing() {
    let dir = tempfile::tempdir().unwrap();
    let config = common::write_config(
        dir.path(),
        &json!({
            "connections": [{"alias":"reader", "driver_id":"postgresql", "host":"127.0.0.1",
                             "port":1, "database":"fixture", "username":"reader", "tls":"disabled", "enabled":true}]
        }),
    );
    enable_access(&config, dir.path());
    assert!(
        manage_access(&config, dir.path(), &["read-only", "off", "--yes"])
            .status
            .success()
    );
    let mut stdio = Stdio::start(&config, dir.path());
    verify_other_entries_are_closed(&mut stdio, "fixture");
    for tool in [
        "list_tables",
        "get_database_schema",
        "describe_table",
        "list_indexes",
        "list_foreign_keys",
        "list_constraints",
        "get_table_ddl",
        "get_table_statistics",
    ] {
        let denied = stdio.call(
            tool,
            json!({
                "connection_alias": "reader", "database": "fixture", "table": "samples",
            }),
            true,
        );
        assert_eq!(
            denied["error"]["code"], "mcp.invalid_argument",
            "{tool}: {denied}"
        );
    }
    assert_eq!(
        stdio.call("list_connections", json!({}), false)["connections"][0]["connection_status"],
        "not_connected"
    );
    let denied = stdio.query(QUERY, "reader", "", "VALUES (1)", true);
    assert_eq!(denied["error"]["code"], "mcp.readonly_violation");
    stdio.close();
}

fn verify_metadata(stdio: &mut Stdio, database: &str, alternate: &str) {
    let catalog = stdio.call(
        "list_databases",
        json!({"connection_alias":"reader"}),
        false,
    );
    assert!((1..=2).contains(&catalog["count"].as_u64().unwrap()));
    for database in [database, alternate] {
        let schema =
            json!({"connection_alias":"reader", "database":database, "schema":"mcp_fixture"});
        let tables = stdio.call("list_tables", schema.clone(), false);
        assert_eq!(tables["database"], database);
        assert_eq!(tables["schema"], "mcp_fixture");
        assert_eq!(
            tables["tables"],
            json!([{"name":"samples", "kind":"table"}, {"name":"session_info", "kind":"view"}])
        );
        assert_eq!(tables["truncated"], true);

        let mut object = schema.clone();
        object["table"] = json!("samples");
        let described = stdio.call("describe_table", object.clone(), false);
        assert_eq!(described["columns"][0]["comment"], database);
        assert_eq!(described["primary_key"][0]["name"], "id");
        let indexes = stdio.call("list_indexes", object.clone(), false);
        assert_eq!(indexes["indexes"][0]["name"], "samples_pkey");
        let stats = stdio.call("get_table_statistics", object.clone(), false);
        assert_eq!(stats["source"], "pg_class");
        assert_eq!(stats["row_count_kind"], "estimate");
        assert!(stats["data_bytes"].as_u64().is_some_and(|size| size > 0));

        let mut request = schema.clone();
        request["page_size"] = json!(1);
        let first = stdio.call("get_database_schema", request.clone(), false);
        assert_eq!(first["objects"][0]["name"], "samples");
        request["page_token"] = first["next_page_token"].clone();
        let second = stdio.call("get_database_schema", request.clone(), false);
        assert_eq!(second["objects"][0]["name"], "session_info");
        request["schema"] = json!(" mcp metadata ");
        let denied = stdio.call("get_database_schema", request, true);
        assert_eq!(denied["error"]["code"], "mcp.invalid_argument");

        object["schema"] = json!(" mcp metadata ");
        let keys = stdio.call("list_foreign_keys", object.clone(), false);
        assert_eq!(
            keys["foreign_keys"][0]["target"],
            json!({
                "database":database, "schema":"mcp_fixture", "table":"samples",
            })
        );
        let constraints = stdio.call("list_constraints", object.clone(), false);
        assert_eq!(constraints["constraints"][0]["kind"], "foreign_key");
        object["schema"] = json!("mcp metadata");
        let denied = stdio.call("describe_table", object.clone(), true);
        assert_eq!(denied["error"]["code"], "metadata.object_not_found");

        object["schema"] = json!("mcp_fixture");
        object["table"] = json!("session_info");
        let view = stdio.call("get_table_ddl", object.clone(), false);
        assert_eq!(view["object_type"], "view");
        assert_eq!(view["source"], "synthesized");
        assert_eq!(view["complete"], false);
        assert!(view["ddl"].as_str().unwrap().contains("CREATE VIEW"));
        assert!(
            view["source_detail"]
                .as_str()
                .unwrap()
                .contains("pg_get_viewdef")
        );
        assert_eq!(view["generator_version"], env!("CARGO_PKG_VERSION"));
        let stats = stdio.call("get_table_statistics", object, false);
        assert_eq!(stats["row_count_kind"], "unknown");
        assert_eq!(stats["size_kind"], "unknown");
    }
    let missing = stdio.call(
        "describe_table",
        json!({
            "connection_alias":"reader", "database":"sqarvo_missing_fixture_db",
            "schema":"mcp_fixture", "table":"samples",
        }),
        true,
    );
    assert_eq!(missing["error"]["code"], "postgresql.database_not_found");
    let denied = stdio.call("list_databases", json!({"connection_alias":"owner"}), true);
    assert_eq!(denied["error"]["code"], "mcp.connection_denied");
}

fn verify_renamed_metadata_scope(stdio: &mut Stdio, database: &str) {
    let mut target = json!({"connection_alias":"reader", "database":database,
        "schema":"mcp_metadata_before_rename"});
    for (tool, entries) in [
        ("list_tables", "tables"),
        ("get_database_schema", "objects"),
    ] {
        let empty = stdio.call(tool, target.clone(), false);
        assert_eq!(empty[entries], json!([]));
    }
    target["schema"] = json!(" ");
    for (tool, entries) in [
        ("list_tables", "tables"),
        ("get_database_schema", "objects"),
    ] {
        let page = stdio.call(tool, target.clone(), false);
        assert_eq!(page["schema"], " ");
        assert_eq!(page[entries][0]["name"], "  ");
    }
    target["table"] = json!("  ");
    let table = stdio.call("describe_table", target.clone(), false);
    assert_eq!(table["table"], "  ");
    assert_eq!(table["columns"][0]["name"], "id");
    let ddl = stdio.call("get_table_ddl", target, false);
    assert_eq!(ddl["source"], "synthesized");
    assert_eq!(ddl["complete"], false);
    assert!(
        ddl["source_detail"]
            .as_str()
            .unwrap()
            .contains("Partitioning")
    );
    assert_eq!(ddl["generator_version"], env!("CARGO_PKG_VERSION"));
}

fn verify_detailed_page_and_snapshot_cleanup(stdio: &mut Stdio, database: &str) {
    let pid = stdio.reader(SESSION_INFO)["rows"][0][0].clone();
    let mut request = json!({"connection_alias":"reader", "database":database,
        "schema":" mcp metadata ", "tables":["samples"], "include_columns":true,
        "include_indexes":true, "include_foreign_keys":true});
    let details = stdio.call("get_database_schema", request.clone(), false);
    assert_eq!(details["objects"][0]["columns"][0]["name"], "ref");
    assert_eq!(details["objects"][0]["indexes"], json!([]));
    assert_eq!(
        details["objects"][0]["foreign_keys"][0]["target"]["table"],
        "samples"
    );

    request["page_token"] = json!("invalid");
    let denied = stdio.call("get_database_schema", request, true);
    assert_eq!(denied["error"]["code"], "mcp.invalid_argument");
    assert_eq!(stdio.reader(SESSION_INFO)["rows"][0][0], pid);
}

fn catalog_fixture_process(database: &str, container: &str) -> Command {
    let mut command = Command::new("podman");
    command.args([
        "exec",
        "-i",
        container,
        "sh",
        "-ec",
        r#"database="$1"; shift; exec psql -XAtq -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$database" "$@""#,
        "sh",
        database,
    ]);
    command
}

fn verify_inflight_metadata_cleanup(stdio: &mut Stdio, database: &str, container: &str) {
    assert!(container.starts_with("sqarvo-") && database.starts_with("sqarvo_mcp_pg_"));
    // Open and warm the observer before locking the system catalog so its login
    // and view expansion do not wait on the same lock as the request.
    let mut observer = catalog_fixture_process(database, container)
        .stdin(ProcessStdio::piped())
        .stdout(ProcessStdio::piped())
        .spawn()
        .unwrap();
    let mut observer_input = observer.stdin.take().unwrap();
    let mut observer_output = BufReader::new(observer.stdout.take().unwrap());
    let mut scalar = |sql: &str| {
        writeln!(observer_input, "{sql};").unwrap();
        observer_input.flush().unwrap();
        let mut line = String::new();
        assert_ne!(observer_output.read_line(&mut line).unwrap(), 0);
        line.trim().to_owned()
    };
    let argument = json!({
        "connection_alias": "reader",
        "database": database,
        "schema": " mcp metadata ",
        "table": "samples",
    });
    stdio.call("list_constraints", argument.clone(), false);
    let waiting = "SELECT coalesce((SELECT pid::text FROM pg_stat_activity \
         WHERE usename='sqarvo_mcp_fixture_reader' AND datname=current_database() \
         AND wait_event_type='Lock' AND wait_event='relation' AND xact_start IS NOT NULL LIMIT 1), '')";
    assert_eq!(scalar(waiting), "");
    let mut locker = catalog_fixture_process(database, container)
        .stdin(ProcessStdio::piped())
        .stdout(ProcessStdio::piped())
        .spawn()
        .unwrap();
    let mut input = locker.stdin.take().unwrap();
    let mut output = BufReader::new(locker.stdout.take().unwrap());
    writeln!(
        input,
        "SET idle_in_transaction_session_timeout='12s';\nBEGIN;\nLOCK TABLE pg_catalog.pg_constraint IN ACCESS EXCLUSIVE MODE NOWAIT;\n\\echo LOCKED"
    )
    .unwrap();
    input.flush().unwrap();
    let mut ready = String::new();
    output.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "LOCKED");

    stdio.id += 1;
    stdio.server.send(&json!({
        "jsonrpc": "2.0", "id": stdio.id, "method": "tools/call",
        "params": { "name": "list_constraints", "arguments": argument },
    }));
    let deadline = Instant::now() + Duration::from_millis(1800);
    let blocked_pid = loop {
        if let Ok(pid) = scalar(waiting).parse::<i64>() {
            break Some(pid);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let response = stdio.server.next_message();
    let pid = blocked_pid.unwrap_or_else(|| {
        let seen = scalar("SELECT coalesce(string_agg(concat_ws('|', pid, state, wait_event_type, wait_event, left(query, 100)), ','), '') FROM pg_stat_activity WHERE usename='sqarvo_mcp_fixture_reader'");
        panic!("metadata catalog transaction wait: {seen}, result: {response}");
    });
    assert_eq!(response["id"], stdio.id);
    assert_eq!(
        assert_call_result(&response, true)["structuredContent"]["error"]["code"],
        "mcp.query_timeout"
    );
    writeln!(input, "ROLLBACK;").unwrap();
    drop(input);
    assert!(locker.wait().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(5);
    while scalar(&format!(
        "SELECT count(*) FROM pg_stat_activity WHERE pid={pid}"
    )) != "0"
    {
        assert!(
            Instant::now() < deadline,
            "metadata timeout must retire the original PID"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let restored = stdio.reader(SESSION_INFO)["rows"][0][0].as_i64().unwrap();
    assert_ne!(restored, pid);
    assert_eq!(
        scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE usename='sqarvo_mcp_fixture_reader' \
             AND state='idle in transaction'"
        ),
        "0"
    );
    drop(observer_input);
    assert!(observer.wait().unwrap().success());
    println!(
        "PostgreSQL catalog wait timed out inside metadata transaction, retired old PID and released the sole permit"
    );
}

#[test]
#[ignore = "requires disposable PostgreSQL 16/18 TLS fixtures prepared with postgresql_mcp_read.sql"]
fn postgres_stdio_read_and_explain_guard_native_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let database = required("SQARVO_MCP_PG_DATABASE");
    let alternate = required("SQARVO_MCP_PG_OTHER_DATABASE");
    assert_ne!(database, alternate);
    let port: u16 = required("SQARVO_MCP_PG_PORT").parse().unwrap();
    let major: i64 = required("SQARVO_MCP_PG_MAJOR").parse().unwrap();
    assert!(matches!(major, 16 | 18));
    let tls_name = required("SQARVO_MCP_PG_TLS_NAME");
    let ca = std::fs::read_to_string(required("SQARVO_MCP_PG_CA")).unwrap();
    let profile = |alias, username, reference| {
        json!({
            "alias": alias, "driver_id": "postgresql", "host": "127.0.0.1", "port":port,
            "database":database, "username":username, "enabled":true,
            "tls":"verify_full", "tls_server_name":tls_name,
            "credential_ref":std::env::var(reference).ok(), "properties":{"tls_ca_pem":ca}
        })
    };
    let config = common::write_config(
        dir.path(),
        &json!({
            "connections":[
                profile("reader","sqarvo_mcp_fixture_reader","SQARVO_MCP_PG_READER_CREDENTIAL_REF"),
                profile("owner","sqarvo_mcp_fixture_owner","SQARVO_MCP_PG_OWNER_CREDENTIAL_REF")
            ],
            "query_limits":{"max_rows":2,"max_result_bytes":1024,"max_concurrency":1,"timeout_ms":2500}
        }),
    );
    enable_access(&config, dir.path());
    let mut stdio = Stdio::start(&config, dir.path());
    verify_reads(&mut stdio, &database, &alternate, major);
    verify_metadata(&mut stdio, &database, &alternate);
    verify_renamed_metadata_scope(&mut stdio, &alternate);
    verify_detailed_page_and_snapshot_cleanup(&mut stdio, &database);
    if let Ok(container) = std::env::var("SQARVO_MCP_PG_CATALOG_TEST_CONTAINER") {
        verify_inflight_metadata_cleanup(&mut stdio, &database, &container);
    }
    assert!(
        manage_access(&config, dir.path(), &["read-only", "off", "--yes"])
            .status
            .success()
    );
    verify_rejections(&mut stdio);
    verify_other_entries_are_closed(&mut stdio, &database);
    let bounded_pid = stdio.reader(SESSION_INFO)["rows"][0][0].as_i64().unwrap();
    let bounded = stdio.reader("SELECT id, payload FROM mcp_fixture.slow_tail");
    assert_eq!(bounded["row_count"], 1);
    assert_eq!(bounded["truncated_reason"], "bytes");
    let count_pid =
        |pid| format!("SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE pid = {pid}");
    assert_eq!(stdio.reader(&count_pid(bounded_pid))["rows"], json!([[0]]));
    let pid = stdio.reader(SESSION_INFO)["rows"][0][0].as_i64().unwrap();
    let expired = stdio.query(QUERY, "reader", "", "SELECT id FROM mcp_fixture.slow", true);
    assert_eq!(expired["error"]["code"], "mcp.query_timeout");
    assert_eq!(stdio.reader(&count_pid(pid))["rows"], json!([[0]]));
    let fresh = stdio.reader(SESSION_INFO)["rows"][0][0].clone();
    assert_ne!(
        fresh,
        json!(pid),
        "timeout must retire the physical session"
    );
    assert!(
        manage_access(&config, dir.path(), &["off"])
            .status
            .success()
    );
    for tool in [QUERY, EXPLAIN] {
        let revoked = stdio.query(tool, "reader", "", "SELECT 1", true);
        assert_eq!(revoked["error"]["code"], "mcp.connection_denied");
    }
    let revoked = stdio.call("list_databases", json!({"connection_alias":"reader"}), true);
    assert_eq!(revoked["error"]["code"], "mcp.connection_denied");
    enable_access(&config, dir.path());
    assert_ne!(stdio.reader(SESSION_INFO)["rows"][0][0], fresh);
    eprintln!(
        "PostgreSQL {major} stdio verified: TLS, read-only mode, plans, roles, database and schema routing, metadata, budgets, timeout and revocation"
    );
    stdio.close();
}
