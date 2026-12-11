//! Native probes for the fallback FreeTDS ODBC backend, with no host-wide DSN.

mod common;

use std::{
    thread,
    time::{Duration, Instant},
};

use odbc_api::{
    Connection, ConnectionOptions, Cursor, CursorRow, Environment, Error, IntoParameter,
    ResultSetMetadata, escape_attribute_value,
    handles::{AsStatementRef, Statement},
};
use odbc_sys::{HStmt, SQLCancel, SqlReturn};

use common::{Fixture, RESULTS, TRANSACTIONS, required};

fn checked<T>(result: Result<T, Error>, step: &str) -> T {
    result.unwrap_or_else(|error| {
        if let Error::Diagnostics { record, .. } = error {
            panic!(
                "{step} failed (ODBC SQLSTATE {})",
                String::from_utf8_lossy(&record.state.0)
            );
        }
        panic!("{step} failed before an ODBC diagnostic was available");
    })
}

fn connect<'a>(
    env: &'a Environment,
    fixture: &Fixture,
    name: Option<&str>,
) -> Result<Connection<'a>, Error> {
    let attributes = [
        ("Driver", required("D04_ODBC_DRIVER")),
        ("Servername", "d04_fixture".to_owned()),
        ("Database", fixture.database.clone()),
        ("UID", fixture.user.clone()),
        ("PWD", fixture.password.clone()),
        ("TDS_Version", "7.4".to_owned()),
        ("Encryption", "require".to_owned()),
        ("ClientCharset", "UTF-8".to_owned()),
    ];
    let freetds = std::fs::read_to_string(required("FREETDSCONF"))
        .expect("read private FreeTDS configuration");
    assert!(setting(
        &freetds,
        "host",
        &fixture.endpoint().ip().to_string()
    ));
    assert!(setting(&freetds, "port", &fixture.port.to_string()));
    let mut config = String::new();
    for (key, value) in attributes {
        config.push_str(key);
        config.push('=');
        config.push_str(&escape_attribute_value(&value));
        config.push(';');
    }
    if let Some(name) = name {
        config.push_str("HostNameInCertificate=");
        config.push_str(&escape_attribute_value(name));
        config.push(';');
    }
    let options = ConnectionOptions {
        login_timeout_sec: Some(5),
        ..Default::default()
    };
    env.connect_with_connection_string(&config, options)
}

fn setting(config: &str, name: &str, expected: &str) -> bool {
    config
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| key.trim().eq_ignore_ascii_case(name) && value.trim() == expected)
}

fn text(row: &mut CursorRow<'_>, index: u16) -> Option<String> {
    let mut wide = Vec::new();
    checked(
        row.get_wide_text(index, &mut wide),
        "read bounded fixture text",
    )
    .then(|| String::from_utf16(&wide).expect("ODBC emitted valid UTF-16"))
}

fn first_column(conn: &Connection<'_>, sql: &str) -> String {
    let mut cursor = checked(conn.execute(sql, (), Some(5)), "run fixture singleton")
        .expect("expected result set");
    let mut row = checked(cursor.next_row(), "fetch fixture singleton").expect("expected one row");
    text(&mut row, 1).expect("expected non-null fixture field")
}

#[test]
#[ignore = "requires the disposable SQL Server fixture with FreeTDS configured to trust its CA"]
fn verify_tls_and_wrong_hostname() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let ca = fixture.ca.as_deref().expect("TLS fixture CA required");
    let config = std::fs::read_to_string(required("FREETDSCONF"))
        .expect("read private FreeTDS configuration");
    assert!(setting(&config, "ca file", ca));
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, Some(name)),
        "connect with verified TLS",
    );
    assert_eq!(first_column(&conn, "SELECT DB_NAME()"), fixture.database);
    assert!(connect(&env, &fixture, Some("wrong.fixture.invalid")).is_err());
}

#[test]
#[ignore = "run separately with FREETDSCONF pointing to an untrusted CA"]
fn rejects_untrusted_tls_certificate() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let env = checked(Environment::new(), "create ODBC environment");
    assert!(connect(&env, &fixture, Some(name)).is_err());
}

#[test]
#[ignore = "requires Proxy's disposable SQL Server fixture and a FreeTDS ODBC driver"]
fn native_cancel_interrupts_wait_and_preserves_session() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect target session",
    );
    let unrelated = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect unrelated session",
    );
    let spid = first_column(&conn, "SELECT @@SPID");
    let unrelated_spid = first_column(&unrelated, "SELECT @@SPID");
    assert_ne!(spid, unrelated_spid);
    let mut stmt = checked(conn.preallocate(), "allocate statement");
    checked(
        stmt.set_query_timeout_sec(25),
        "set cancellation probe timeout",
    );
    let raw = stmt.as_stmt_ref().as_sys().0.expose_provenance();
    let started = Instant::now();
    thread::scope(|scope| {
        let cancellation = scope.spawn(move || {
            thread::sleep(Duration::from_millis(750));
            let handle = HStmt(std::ptr::with_exposed_provenance_mut(raw));
            // SQLCancel supports a caller on another thread. `stmt` is owned outside the
            // scope and is not closed or freed until this cancellation thread has joined.
            unsafe { SQLCancel(handle) }
        });
        let result = stmt.execute("WAITFOR DELAY '00:00:20'; SELECT 43", ());
        let cancel = cancellation.join().expect("cancellation thread must join");
        assert!(matches!(
            cancel,
            SqlReturn::SUCCESS | SqlReturn::SUCCESS_WITH_INFO
        ));
        match result {
            Err(Error::Diagnostics { record, .. }) => assert_eq!(&record.state.0, b"HY008"),
            _ => panic!("the running query did not report ODBC cancellation"),
        }
    });
    println!(
        "SQLCancel settled after {} ms",
        started.elapsed().as_millis()
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(first_column(&conn, "SELECT @@SPID"), spid);
    assert_eq!(first_column(&unrelated, "SELECT @@SPID"), unrelated_spid);
}

#[test]
#[ignore = "requires Proxy's disposable SQL Server fixture and a FreeTDS ODBC driver"]
fn binds_a_catalog_metadata_filter() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    let schema = "dbo".into_parameter();
    let mut cursor = checked(
        conn.execute(
            "SELECT name FROM sys.schemas WHERE name = ?",
            &schema,
            Some(5),
        ),
        "submit bound schema lookup",
    )
    .expect("expected schema result set");
    let mut row =
        checked(cursor.next_row(), "read bound schema lookup").expect("expected dbo schema");
    assert_eq!(text(&mut row, 1).as_deref(), Some("dbo"));
}

#[test]
#[ignore = "requires Proxy's disposable SQL Server fixture and a FreeTDS ODBC driver"]
fn streams_ordered_results_and_preserves_money() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    println!(
        "SQL Server product version {}",
        first_column(
            &conn,
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS varchar(40))"
        )
    );
    assert_eq!(first_column(&conn, "SELECT DB_NAME()"), fixture.database);
    let mut cursor = checked(
        conn.execute(RESULTS, (), Some(15)),
        "execute ordered and typed results",
    )
    .expect("expected row cursor");
    let mut sequence = 0;
    while let Some(mut row) = checked(cursor.next_row(), "fetch bounded row") {
        sequence += 1;
        let mut number = 0i32;
        checked(row.get_data(1, &mut number), "decode int32 row index");
        assert_eq!(number, sequence);
        if sequence % 128 == 0 {
            thread::yield_now();
        }
    }
    assert_eq!(sequence, 100_000);
    let mut typed =
        checked(cursor.more_results(), "advance to typed rows").expect("second result set");
    let mut row = checked(typed.next_row(), "fetch typed row").expect("one typed row");
    let guid = text(&mut row, 1).expect("non-null GUID");
    assert!(guid.eq_ignore_ascii_case("a3e69126-6bc4-4d9e-b7fc-e99cb4af782a"));
    let date = text(&mut row, 2).expect("non-null DATETIMEOFFSET");
    assert!(date.contains("12:34:56.1234567") && date.ends_with("+03:00"));
    assert_eq!(text(&mut row, 3).as_deref(), Some("922337203685477.5807"));
    assert_eq!(text(&mut row, 4).as_deref(), Some("-922337203685477.5808"));
    assert_eq!(
        text(&mut row, 5).as_deref(),
        Some("0.99999999999999999999999999999999999999")
    );
    assert_eq!(text(&mut row, 6).as_deref(), Some("汉字😀"));
    assert_eq!(text(&mut row, 7).as_deref(), Some(""));
    assert_eq!(text(&mut row, 8), None);
    let mut binary = Vec::new();
    assert!(checked(row.get_binary(9, &mut binary), "decode VARBINARY"));
    assert_eq!(binary, [0, 255, 7]);
    assert!(checked(typed.next_row(), "check final row").is_none());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run in a fresh process against the disposable fixture to measure native LOB memory"]
fn does_not_materialize_the_entire_native_lob() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    let before = common::peak_resident_kib();
    let mut cursor = checked(
        conn.execute(common::LOB_QUERY, (), Some(15)),
        "submit LOB fixture",
    )
    .expect("expected result set");
    let mut row = checked(cursor.next_row(), "fetch LOB row").expect("expected LOB row");
    let mut prefix = odbc_api::parameter::VarBinaryArray::<128>::NULL;
    checked(
        row.get_data(1, &mut prefix),
        "read 128 byte prefix via SQLGetData",
    );
    assert_eq!(prefix.as_bytes(), Some(&[b'x'; 128][..]));
    assert!(!prefix.is_complete());
    let growth = common::peak_resident_kib().saturating_sub(before);
    println!(
        "32 MiB VARBINARY(MAX) with a 128-byte SQLGetData buffer peak resident growth: {growth} KiB"
    );
    assert!(
        growth < common::LOB_BYTES / 2048,
        "native decoder materialized the LOB"
    );
}

#[test]
#[ignore = "requires Proxy's disposable SQL Server fixture and a FreeTDS ODBC driver"]
fn verifies_exceptional_transaction_states() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    let mut states = Vec::new();
    for batch in common::script_batches(TRANSACTIONS) {
        let mut cursor = checked(
            conn.execute(batch, (), Some(5)),
            "submit transaction fixture batch",
        );
        while let Some(mut result) = cursor {
            let columns = checked(result.num_result_cols(), "inspect transaction result width");
            while let Some(mut row) = checked(result.next_row(), "read transaction fixture row") {
                if columns == 2 {
                    states.push((text(&mut row, 1), text(&mut row, 2)));
                }
            }
            cursor = checked(result.more_results(), "advance transaction result stream");
        }
    }
    let expected = [("1", "1"), ("-1", "1"), ("0", "0")]
        .map(|(state, depth)| (Some(state.to_owned()), Some(depth.to_owned())));
    assert_eq!(states, expected);
}
