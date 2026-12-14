use std::io::Read;
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::{Duration, Instant};

use oracle::sql_type::{Clob, Lob};
use oracle::{Connection, Version};

const FIXTURE_USER: &str = "SQARVO_D05_FIXTURE";
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

fn descriptor(host: &str, port: u16, service: &str) -> Option<String> {
    if !matches!(host, "localhost" | "127.0.0.1")
        || port == 0
        || service.is_empty()
        || service.len() > 255
        || !service
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return None;
    }
    Some(format!(
        "(DESCRIPTION=(CONNECT_TIMEOUT=5)(TRANSPORT_CONNECT_TIMEOUT=3)(RETRY_COUNT=0)\
         (ADDRESS=(PROTOCOL=TCPS)(HOST={host})(PORT={port}))\
         (CONNECT_DATA=(SERVICE_NAME={service}))(SECURITY=(SSL_SERVER_DN_MATCH=YES)))"
    ))
}

#[test]
fn fixture_only_generates_verified_tcps_descriptors() {
    let value = descriptor("localhost", 2484, "fixture.test").expect("valid fixture endpoint");
    assert_eq!(value.matches("(ADDRESS=").count(), 1);
    assert!(value.contains("(PROTOCOL=TCPS)"));
    assert!(!value.contains("(PROTOCOL=TCP)"));
    assert!(value.contains("(SSL_SERVER_DN_MATCH=YES)"));
    assert!(descriptor("db.example", 2484, "fixture").is_none());
    assert!(descriptor("localhost", 0, "fixture").is_none());
    for invalid in [
        "",
        "fixture)(SECURITY=(SSL_SERVER_DN_MATCH=NO))",
        "srv/a",
        "srv\0",
    ] {
        assert!(descriptor("localhost", 2484, invalid).is_none());
    }
}

#[track_caller]
fn checked<T>(step: &str, result: oracle::Result<T>) -> T {
    result.unwrap_or_else(|error| {
        panic!(
            "{step} failed (ORA code {:?}, DPI code {:?})",
            error.oci_code(),
            error.dpi_code()
        )
    })
}

fn connect(password: &str, descriptor: &str) -> Connection {
    let connection = checked(
        "connect to disposable Oracle fixture",
        Connection::connect(FIXTURE_USER, password, descriptor),
    );
    checked(
        "set native call timeout",
        connection.set_call_timeout(Some(CALL_TIMEOUT)),
    );
    connection
}

fn assert_certificate_rejected(
    password: &str,
    descriptor: &str,
    scenario: &str,
    expected_codes: &[i32],
) {
    let Err(error) = Connection::connect(FIXTURE_USER, password, descriptor) else {
        panic!("{scenario}: connection unexpectedly succeeded");
    };
    let code = error.oci_code();
    assert!(
        code.is_some_and(|code| expected_codes.contains(&code)),
        "{scenario}: expected a certificate error, ORA={code:?}, DPI={:?}",
        error.dpi_code()
    );
    println!("{scenario}: ORA={code:?}");
}

fn verify_bounded_read(connection: &Connection) {
    const ROWS: u32 = 257;
    const BATCH: u32 = 32;
    let mut statement = checked(
        "prepare bounded row query",
        connection
            .statement("SELECT LEVEL FROM dual CONNECT BY LEVEL <= :1")
            .fetch_array_size(BATCH)
            .prefetch_rows(0)
            .build(),
    );
    let mut rows = checked(
        "start bounded row query",
        statement.query_as::<u32>(&[&ROWS]),
    );
    let mut offset = 0;
    loop {
        let mut values = Vec::new();
        for row in rows.by_ref().take(BATCH as usize) {
            values.push(checked("fetch bounded row", row));
        }
        if values.is_empty() {
            break;
        }
        for value in values {
            offset += 1;
            assert_eq!(value, offset);
        }
    }
    assert_eq!(offset, ROWS);

    let parts = ["TO_CLOB(RPAD('x', 4000, 'x'))"; 16].join(" || ");
    let sql = format!("SELECT {parts} FROM dual");
    let mut statement = checked(
        "prepare LOB locator query",
        connection
            .statement(&sql)
            .fetch_array_size(1)
            .prefetch_rows(0)
            .lob_locator()
            .build(),
    );
    let mut lob: Clob = checked("fetch CLOB locator", statement.query_row_as(&[]));
    assert_eq!(checked("get CLOB size", lob.size()), 64_000);
    let mut prefix = [0; 256];
    assert!(
        lob.read_exact(&mut prefix).is_ok(),
        "read bounded CLOB prefix"
    );
    assert_eq!(prefix, [b'x'; 256]);
    println!("read {ROWS} rows in batches of at most {BATCH}, and only a 256-byte CLOB prefix");
}

fn verify_native_cancel(target: &Connection, other: &Connection) {
    thread::scope(|scope| {
        let (started, ready) = sync_channel(0);
        let work = scope.spawn(move || {
            started.send(()).expect("cancellation test receiver");
            target
                .execute("BEGIN DBMS_SESSION.SLEEP(20); END;", &[])
                .map(|_| ())
        });
        let independent = scope.spawn(|| {
            checked(
                "independent call",
                other.execute("BEGIN DBMS_SESSION.SLEEP(3); END;", &[]),
            );
        });
        ready
            .recv_timeout(Duration::from_secs(2))
            .expect("worker ready");
        thread::sleep(Duration::from_millis(500));
        assert!(!work.is_finished(), "target work must be in progress");
        let start = Instant::now();
        checked("native cancellation", target.break_execution());
        let error = work
            .join()
            .expect("query worker")
            .expect_err("target must be cancelled");
        assert_eq!(error.oci_code(), Some(1013));
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "cancel did not interrupt the target call promptly"
        );
        independent.join().expect("unrelated session must complete");
    });
    checked("query after cancellation", target.ping());
    println!("native break produced ORA-01013; independent session completed");
}

fn verify_types_and_transactions(connection: &Connection, observer: &Connection) {
    let (number, raw, empty): (String, Vec<u8>, Option<String>) = checked(
        "read exact NUMBER, RAW and empty string",
        connection.query_row_as(
            "SELECT CAST(12345678901234567890123456789012345678 AS NUMBER(38)), \
             HEXTORAW('00FF'), CAST('' AS VARCHAR2(1)) FROM dual",
            &[],
        ),
    );
    assert_eq!(number, "12345678901234567890123456789012345678");
    assert_eq!(raw, [0, 255]);
    assert_eq!(empty, None);

    let count = |session: &Connection| -> u32 {
        checked(
            "count temporary fixture rows",
            session.query_row_as("SELECT COUNT(*) FROM SQARVO_D05_TX", &[]),
        )
    };
    let insert = "INSERT INTO SQARVO_D05_TX (ID) VALUES (:1)";
    assert_eq!(count(observer), 0, "use a fresh fixture table");
    checked("insert before rollback", connection.execute(insert, &[&1]));
    assert_eq!(count(connection), 1);
    assert_eq!(count(observer), 0);
    checked("rollback", connection.rollback());
    assert_eq!(count(connection), 0);
    checked("insert before commit", connection.execute(insert, &[&2]));
    checked("commit", connection.commit());
    assert_eq!(count(observer), 1);
    checked(
        "delete test row",
        connection.execute("DELETE FROM SQARVO_D05_TX WHERE ID = :1", &[&2]),
    );
    checked("commit fixture cleanup", connection.commit());
    assert_eq!(count(observer), 0);
    println!("exact NUMBER, RAW, empty string/NULL, rollback and cross-session commit verified");
}

fn fixture_endpoint(host: &str) -> String {
    assert!(
        std::env::var("SQARVO_D05_DISPOSABLE").is_ok_and(|value| value == "1"),
        "confirm the fixture is disposable"
    );
    assert!(
        std::env::var_os("TNS_ADMIN").is_some_and(|path| !path.is_empty()),
        "select the fixture client configuration with TNS_ADMIN"
    );
    let service = std::env::var("SQARVO_D05_SERVICE").expect("set the fixture service name");
    let port = std::env::var("SQARVO_D05_TCPS_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .expect("set the fixture port in SQARVO_D05_TCPS_PORT");
    descriptor(host, port, &service).expect("valid loopback fixture endpoint")
}

fn fixture_password() -> String {
    rpassword::prompt_password("Temporary Oracle fixture password: ")
        .expect("read fixture password from the terminal")
}

#[test]
#[ignore = "requires disposable Oracle and a trusted client wallet; see README"]
fn disposable_oracle_tcps_and_native_operations() {
    let valid = fixture_endpoint("localhost");
    let wrong_name = fixture_endpoint("127.0.0.1");
    let client = checked("load provided Oracle Client", Version::client());
    let password = fixture_password();
    let connection = connect(&password, &valid);
    let (server, _) = checked("get Oracle server version", connection.server_version());
    println!("Oracle Client {client}; Oracle Database {server}");
    let protocol: String = checked(
        "read Oracle Net protocol",
        connection.query_row_as(
            "SELECT SYS_CONTEXT('USERENV', 'NETWORK_PROTOCOL') FROM dual",
            &[],
        ),
    );
    assert!(
        protocol.eq_ignore_ascii_case("tcps"),
        "expected native TCPS session"
    );
    println!("server reports TCPS for the trusted session");
    assert_certificate_rejected(
        &password,
        &wrong_name,
        "wrong certificate identity",
        &[29002, 24263],
    );
    let other = connect(&password, &valid);
    drop(password);

    verify_bounded_read(&connection);
    verify_native_cancel(&connection, &other);
    verify_types_and_transactions(&connection, &other);
    checked("close observed Oracle session", other.close());
    checked("close Oracle session", connection.close());
}

#[test]
#[ignore = "requires disposable Oracle and a separate client wallet without the fixture CA; see README"]
fn disposable_oracle_rejects_untrusted_certificate_chain() {
    let endpoint = fixture_endpoint("localhost");
    let client = checked("load provided Oracle Client", Version::client());
    println!("Oracle Client {client}");
    assert_certificate_rejected(
        &fixture_password(),
        &endpoint,
        "untrusted certificate chain",
        &[29024],
    );
}
