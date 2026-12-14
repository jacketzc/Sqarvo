//! Stdio acceptance on a disposable PG16/18 database and fixture login both
//! named `d03_write_75633715`. The owner applies `postgresql_write_fixture.sql`.
//! Set `D03_WRITE_FIXTURE_PORT`, `D03_WRITE_FIXTURE_CA`, `D03_WRITE_FIXTURE_MAJOR`,
//! and, for password authentication, `D03_WRITE_FIXTURE_CREDENTIAL_REF` to a
//! temporary system keyring reference. Run with `--ignored --nocapture`.

#![cfg(target_os = "linux")]

mod common;

use serde_json::{Value, json};
use sqarvo_driver_api::{ConnectionParams, DriverId, TlsMode};
use sqarvo_local_store::{AppPaths, ConnectionProfile, McpAccessPolicy, ProfileStore};
use std::path::Path;

const DB: &str = "d03_write_75633715";
const SCHEMA: &str = "Fixture.Schema";
const TABLE: &str = "Mixed\"Table";

struct Stdio {
    server: common::Server,
    id: u64,
}
impl Stdio {
    fn open(config: &Path, home: &Path) -> Self {
        let mut server = common::Server::spawn(config, home);
        common::handshake(&mut server, "2025-11-25", "2025-11-25", 1);
        Self { server, id: 1 }
    }

    fn call(&mut self, tool: &str, args: Value, failure: bool) -> Value {
        self.id += 1;
        let reply = common::call_tool(&mut self.server, self.id, tool, args, None);
        common::assert_call_result(&reply, failure)["structuredContent"].clone()
    }

    fn begin(&mut self) -> Value {
        let response = self.call("begin_transaction", target(json!({})), false);
        assert_eq!(response["schema"], SCHEMA);
        assert_eq!(response["database"], DB);
        assert_eq!(response["isolation_level"], "read_committed");
        response["transaction_id"].clone()
    }

    fn read(&mut self, sql: &str) -> Value {
        self.call(
            "execute_readonly_query",
            json!({"connection_alias":"fixture","database":DB,"sql":sql}),
            false,
        )["rows"]
            .clone()
    }

    fn close(mut self) {
        self.server.close_stdin();
        let outcome = self.server.wait();
        assert!(outcome.status.success(), "{}", outcome.stderr);
        outcome.assert_protocol_purity();
    }
}

fn target(mut args: Value) -> Value {
    args["connection_alias"] = json!("fixture");
    args["database"] = json!(DB);
    args["schema"] = json!(SCHEMA);
    args
}

fn authorizations(store: &ProfileStore, read_only: bool) {
    store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only,
        })
        .unwrap();
}

fn setup(home: &Path) -> (ProfileStore, std::path::PathBuf) {
    let port: u16 = std::env::var("D03_WRITE_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    setup_on_port(home, port)
}

fn setup_on_port(home: &Path, port: u16) -> (ProfileStore, std::path::PathBuf) {
    let store = ProfileStore::new(&AppPaths::from_roots(
        home.join("config/sqarvo"),
        home.join("data/sqarvo"),
        home.join("run"),
    ));
    assert_ne!(port, 5432);
    let credential_ref = if let Ok(password) = std::env::var("D03_WRITE_FIXTURE_PASSWORD") {
        use sqarvo_driver_api::Secret;
        let reference = format!("sqarvo:conn/{}", uuid::Uuid::new_v4());
        sqarvo_local_store::open_default_credential_store()
            .set(&reference, &Secret::new(password))
            .unwrap();
        Some(reference)
    } else {
        std::env::var("D03_WRITE_FIXTURE_CREDENTIAL_REF").ok()
    };
    let profile = store
        .save(
            ConnectionProfile {
                profile_id: uuid::Uuid::nil(),
                revision: 0,
                name: "fixture".to_owned(),
                file_path: String::new(),
                display_name: None,
                last_used: None,
                params: ConnectionParams {
                    driver_id: DriverId::new("postgresql").unwrap(),
                    host: "127.0.0.1".to_owned(),
                    port,
                    database: Some("d03_nonexistent_profile_default".to_owned()),
                    username: Some(DB.to_owned()),
                    credential_ref,
                    tls: TlsMode::VerifyFull,
                    tls_server_name: Some("localhost".to_owned()),
                    properties: std::collections::BTreeMap::from([(
                        "tls_ca_pem".to_owned(),
                        std::fs::read_to_string(std::env::var_os("D03_WRITE_FIXTURE_CA").unwrap())
                            .unwrap(),
                    )]),
                },
            },
            None,
        )
        .unwrap();
    authorizations(&store, false);
    let config = common::write_config(
        home,
        &json!({
            "postgresql_write_profiles": {profile.profile_id.to_string(): profile.revision},
            "query_limits": {"timeout_ms": 5000},
        }),
    );
    (store, config)
}

#[test]
#[ignore = "requires a dedicated PG16/18 TLS fixture and enabled PostgreSQL native dispatch"]
fn postgres_stdio_structured_write_fixture() {
    let home = tempfile::tempdir().unwrap();
    let (store, config) = setup(home.path());
    let mut stdio = Stdio::open(&config, home.path());
    let rows =
        stdio.read(r#"SELECT db_name, version_num, tls FROM "Fixture.Schema".fixture_session"#);
    assert_eq!(rows[0][0], DB);
    assert_eq!(rows[0][2], true);
    let major: u64 = std::env::var("D03_WRITE_FIXTURE_MAJOR")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(major, 16 | 18));
    assert_eq!(rows[0][1].as_u64().unwrap() / 10_000, major);
    println!("physical PostgreSQL fixture: {rows}");

    one_shot(&mut stdio);
    require_database_schema_and_ddl_gate(&mut stdio);
    explicit_transactions(&mut stdio, &store);
    cumulative_budget_rolls_back(&mut stdio);

    let transaction = stdio.begin();
    insert_transaction(&mut stdio, &transaction, 20);
    stdio.close(); // EOF cancels and reclaims an open transaction.
    let mut observer = Stdio::open(&config, home.path());
    assert_eq!(
        observer.read(r#"SELECT id FROM "Fixture.Schema"."Mixed""Table" WHERE id = 20"#),
        json!([])
    );
    observer.close();

    let audits = common::read_audit_records(&common::audit_dir(home.path()));
    assert!(
        audits
            .iter()
            .any(|(_, record)| record["schema"] == SCHEMA && record["database"] == DB)
    );
    let text = serde_json::to_string(&audits).unwrap();
    assert!(!text.contains("synthetic ' bound; --"));
}

fn one_shot(stdio: &mut Stdio) {
    let insert =
        target(json!({"table": TABLE, "rows":[{"id": 17, "body":"synthetic ' bound; --"}]}));
    let mut preview = insert.clone();
    preview["operation"] = json!("insert");
    assert_eq!(
        stdio.call("preview_write", preview, false)["estimated_rows"],
        1
    );
    let result = stdio.call("insert_rows", insert, false);
    assert_eq!(result["transaction_state"], "committed");
    assert_eq!(result["schema"], SCHEMA);
    assert_eq!(
        stdio.read(r#"SELECT body FROM "Fixture.Schema"."Mixed""Table" WHERE id = 17"#),
        json!([["synthetic ' bound; --"]])
    );
    assert_eq!(
        stdio.read(r#"SELECT body FROM "Other.Schema"."Mixed""Table" WHERE id = 17"#),
        json!([["other schema"]])
    );

    for (tool, args) in [
        (
            "insert_rows",
            json!({"table":"insert_minimal","rows":[{"id":17}]}),
        ),
        (
            "update_rows",
            json!({"table":"update_minimal","changes":{"body":"updated"},"conditions":[{"column":"id","operator":"eq","value":1}]}),
        ),
        (
            "delete_rows",
            json!({"table":"delete_minimal","conditions":[{"column":"id","operator":"eq","value":1}]}),
        ),
    ] {
        assert_eq!(stdio.call(tool, target(args), false)["affected_rows"], 1);
    }

    for (table, condition) in [
        (TABLE, json!({"column":"id","operator":"is_not_null"})),
        (
            "large_table",
            json!({"column":"id","operator":"gte","value":1}),
        ),
    ] {
        let error = stdio.call(
            "delete_rows",
            target(json!({"table":table,"conditions":[condition]})),
            true,
        );
        assert_eq!(error["error"]["code"], "mcp.invalid_argument");
        assert_eq!(error["transaction_state"], "rolled_back");
    }
    let unsafe_table = target(json!({"table":"has_trigger","rows":[{"id":3}]}));
    let error = stdio.call("insert_rows", unsafe_table, true);
    assert_eq!(error["error"]["code"], "capability.unsupported");
    assert_eq!(error["transaction_state"], "rolled_back");
}

fn require_database_schema_and_ddl_gate(stdio: &mut Stdio) {
    let mut args = target(json!({"table":TABLE,"rows":[{"id":30}]}));
    args["database"] = json!("d03_missing_mcp_write");
    let denied = stdio.call("insert_rows", args.clone(), true);
    assert_eq!(denied["error"]["code"], "postgresql.database_not_found");
    args["database"] = json!(DB);
    args.as_object_mut().unwrap().remove("schema");
    let invalid = stdio.call("insert_rows", args, true);
    assert_eq!(invalid["error"]["code"], "mcp.invalid_argument");
    let mut begin = target(json!({}));
    begin["schema"] = json!("D03.Missing.Schema");
    let missing = stdio.call("begin_transaction", begin, true);
    assert_eq!(missing["error"]["code"], "postgresql.object_not_found");
    assert!(missing.get("transaction_id").is_none());
    assert_ne!(missing["state"], "open");
    let denied = stdio.call(
        "drop_table",
        json!({
            "connection_alias":"fixture", "database":DB, "table":"large_table",
            "operation_id":"018f0000-0000-7000-8000-000000000001"
        }),
        true,
    );
    assert_eq!(
        denied["error"]["code"], "capability.unsupported",
        "{denied}"
    );
}

fn insert_transaction(stdio: &mut Stdio, transaction: &Value, id: u32) {
    assert_eq!(
        stdio.call(
            "execute_in_transaction",
            transaction_insert(transaction, id),
            false
        )["affected_rows"],
        1
    );
}

fn transaction_insert(transaction: &Value, id: u32) -> Value {
    json!({"transaction_id":transaction,"operation_id":"insert","operation":"insert",
        "table":TABLE,"rows":[{"id":id}]})
}

#[test]
#[ignore = "requires a TLS fixture and a loopback relay that drops a native terminal reply or holds an INSERT reply"]
fn postgres_stdio_native_transaction_interruption() {
    let mode = std::env::var("D03_WRITE_FAULT_MODE").unwrap();
    let port = std::env::var("D03_WRITE_FAULT_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let (tool, id, state) = match mode.as_str() {
        "commit" => ("commit_transaction", 401, "commit_unknown"),
        "rollback" => ("rollback_transaction", 402, "rollback_unconfirmed"),
        "eof" => ("", 403, "rolled_back"),
        _ => panic!("unknown fixture fault mode"),
    };
    let home = tempfile::tempdir().unwrap();
    let (_, config) = setup_on_port(home.path(), port);
    let mut stdio = Stdio::open(&config, home.path());
    let transaction = stdio.begin();
    if mode == "eof" {
        let marker = std::env::var_os("D03_WRITE_FAULT_MARKER").unwrap();
        let marker = Path::new(&marker);
        assert!(!marker.exists());
        stdio.server.send(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"execute_in_transaction","arguments":transaction_insert(&transaction,id)}}));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !marker.is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "native INSERT did not reach relay"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stdio.server.close_stdin();
        std::fs::write(marker.with_extension("eof"), []).unwrap();
        let outcome = stdio.server.wait();
        assert!(outcome.status.success(), "{}", outcome.stderr);
        outcome.assert_protocol_purity();
    } else {
        insert_transaction(&mut stdio, &transaction, id);
        for _ in 0..2 {
            let result = stdio.call(tool, json!({"transaction_id":transaction}), true);
            assert_eq!(result["state"], state, "{result}");
        }
        stdio.server.close_stdin();
        let outcome = stdio.server.wait();
        outcome.assert_protocol_purity();
    }

    let observer_home = tempfile::tempdir().unwrap();
    let (_, observer_config) = setup(observer_home.path());
    let mut observer = Stdio::open(&observer_config, observer_home.path());
    let rows = observer.read(&format!(
        r#"SELECT id FROM "Fixture.Schema"."Mixed""Table" WHERE id = {id}"#,
    ));
    let expected = if mode == "commit" {
        json!([[id]])
    } else {
        json!([])
    };
    assert_eq!(rows, expected);
    observer.close();
    let audits = common::read_audit_records(&common::audit_dir(home.path()));
    assert!(audits.iter().any(|(_, record)| {
        record["transaction_state"] == state
            && record["database"] == DB
            && record["schema"] == SCHEMA
    }));
    println!(
        "native interruption {mode} checked through stdio, audit and fresh physical read: {state}"
    );
}

fn explicit_transactions(stdio: &mut Stdio, store: &ProfileStore) {
    let visible = r#"SELECT id FROM "Fixture.Schema"."Mixed""Table" WHERE id >= 18 ORDER BY id"#;
    let transaction = stdio.begin();
    let response = stdio.call("execute_in_transaction", json!({"transaction_id":transaction,
        "operation_id":"override","schema":"Other.Schema","operation":"insert","table":TABLE,"rows":[{"id":19}]}), true);
    assert_eq!(response["error"]["code"], "mcp.invalid_argument");
    insert_transaction(stdio, &transaction, 18);
    assert_eq!(stdio.read(visible), json!([]));
    assert_eq!(
        stdio.call(
            "commit_transaction",
            json!({"transaction_id":transaction}),
            false
        )["state"],
        "committed"
    );
    assert_eq!(stdio.read(visible), json!([[18]]));

    let transaction = stdio.begin();
    insert_transaction(stdio, &transaction, 19);
    assert_eq!(stdio.read(visible), json!([[18]]));
    assert_eq!(
        stdio.call(
            "rollback_transaction",
            json!({"transaction_id":transaction}),
            false,
        )["state"],
        "rolled_back"
    );
    assert_eq!(stdio.read(visible), json!([[18]]));

    let transaction = stdio.begin();
    insert_transaction(stdio, &transaction, 19);
    authorizations(store, true);
    let response = stdio.call(
        "commit_transaction",
        json!({"transaction_id":transaction}),
        true,
    );
    assert_eq!(response["state"], "rolled_back");
    assert_eq!(stdio.read(visible), json!([[18]]));
    authorizations(store, false);

    let transaction = stdio.begin();
    let refused = stdio.call(
        "execute_in_transaction",
        json!({"transaction_id":transaction,
       "operation_id":"unsafe","operation":"insert","table":"has_rule","rows":[{"id":2}]}),
        true,
    );
    assert_eq!(refused["state"], "rolled_back");
    assert_eq!(refused["error"]["code"], "capability.unsupported");
}

fn cumulative_budget_rolls_back(stdio: &mut Stdio) {
    let transaction = stdio.begin();
    for (operation, first, last) in [("first", 100, 200), ("second", 200, 300)] {
        let rows: Vec<_> = (first..last).map(|id| json!({"id":id})).collect();
        let response = stdio.call(
            "execute_in_transaction",
            json!({
                "transaction_id":transaction,"operation_id":operation,"operation":"insert",
                "table":"large_table","rows":rows
            }),
            false,
        );
        assert_eq!(response["affected_rows"], 100);
    }
    let refused = stdio.call(
        "execute_in_transaction",
        json!({
            "transaction_id":transaction,"operation_id":"over-limit","operation":"insert",
            "table":"large_table","rows":[{"id":300}]
        }),
        true,
    );
    assert_eq!(refused["state"], "rolled_back");
    assert_eq!(refused["error"]["code"], "mcp.invalid_argument");
    assert_eq!(
        stdio.read(r#"SELECT count(*) FROM "Fixture.Schema".large_table"#),
        json!([[30]])
    );
}
