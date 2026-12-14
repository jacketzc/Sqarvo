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
    let plan = stdio.query(
        EXPLAIN,
        "reader",
        alternate,
        "SELECT a.id FROM mcp_fixture.samples a JOIN mcp_fixture.samples b ON a.id = b.id",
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
            "list_tables",
            json!({ "connection_alias":"reader", "database":database }),
        ),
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
}

#[test]
fn postgres_non_sql_tools_reject_the_profile_before_dialing() {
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
    let denied = stdio.query(QUERY, "reader", "", "VALUES (1)", true);
    assert_eq!(denied["error"]["code"], "mcp.readonly_violation");
    stdio.close();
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
    enable_access(&config, dir.path());
    assert_ne!(stdio.reader(SESSION_INFO)["rows"][0][0], fresh);
    eprintln!(
        "PostgreSQL {major} stdio verified: TLS, read-only mode, plans, roles, database routing, budgets, timeout and revocation"
    );
    stdio.close();
}
