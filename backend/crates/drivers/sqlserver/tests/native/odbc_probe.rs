//! Native probes for an isolated ODBC client, with no shared DSN.

mod common;

use std::{
    collections::BTreeMap,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use odbc_api::{
    Connection, ConnectionOptions, Cursor, CursorRow, Environment, Error, IntoParameter,
    ResultSetMetadata, escape_attribute_value,
    handles::{AsStatementRef, Statement},
};
use odbc_sys::{HStmt, SQLCancel, SqlReturn};

use common::{CertificateRejection, ENCRYPTION_LOOKUP, Fixture, RESULTS, TRANSACTIONS, required};

const FIXTURE_ALIAS: &str = "d04_fixture";
const MICROSOFT_DRIVER: &str = "ODBC Driver 18 for SQL Server";

fn uses_microsoft_driver() -> bool {
    std::env::var("D04_ODBC_DRIVER").as_deref() == Ok(MICROSOFT_DRIVER)
}

fn checked<T>(result: Result<T, Error>, step: &str) -> T {
    result.unwrap_or_else(|error| {
        if let Error::Diagnostics { record, .. } = error {
            panic!(
                "{step} failed (ODBC SQLSTATE {}, native code {})",
                String::from_utf8_lossy(&record.state.0),
                record.native_error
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
    if uses_microsoft_driver() {
        let attributes = [
            ("Driver", MICROSOFT_DRIVER.to_owned()),
            (
                "Server",
                format!("tcp:{},{}", fixture.endpoint().ip(), fixture.port),
            ),
            ("Database", fixture.database.clone()),
            ("UID", fixture.user.clone()),
            ("PWD", fixture.password.clone()),
            ("Encrypt", "yes".to_owned()),
            ("TrustServerCertificate", "no".to_owned()),
            ("ConnectRetryCount", "0".to_owned()),
        ];
        return connect_with_attributes(env, &attributes, name, None);
    }
    connect_with_trace(env, fixture, name, None)
}

fn connect_with_trace<'a>(
    env: &'a Environment,
    fixture: &Fixture,
    name: Option<&str>,
    trace: Option<&Path>,
) -> Result<Connection<'a>, Error> {
    let attributes = [
        ("Driver", required("D04_ODBC_DRIVER")),
        ("Servername", FIXTURE_ALIAS.to_owned()),
        ("Database", fixture.database.clone()),
        ("UID", fixture.user.clone()),
        ("PWD", fixture.password.clone()),
        ("TDS_Version", "7.4".to_owned()),
        ("Encryption", "require".to_owned()),
        ("ClientCharset", "UTF-8".to_owned()),
    ];
    for option in [
        "FREETDS",
        "TDSHOST",
        "TDSPORT",
        "TDSQUERY",
        "DSQUERY",
        "TDSVER",
        "TDSDUMP",
        "TDSDUMPCONFIG",
    ] {
        assert!(
            std::env::var_os(option).is_none(),
            "unexpected FreeTDS override {option}"
        );
    }
    let freetds = std::fs::read_to_string(required("FREETDSCONF"))
        .expect("read private FreeTDS configuration");
    let settings = fixture_alias_settings(&freetds).expect("unambiguous FreeTDS fixture alias");
    assert_eq!(
        settings.get("host"),
        Some(&fixture.endpoint().ip().to_string().as_str())
    );
    assert_eq!(
        settings.get("port"),
        Some(&fixture.port.to_string().as_str())
    );
    connect_with_attributes(env, &attributes, name, trace)
}

fn connect_with_attributes<'a>(
    env: &'a Environment,
    attributes: &[(&str, String)],
    name: Option<&str>,
    trace: Option<&Path>,
) -> Result<Connection<'a>, Error> {
    let mut config = String::new();
    for (key, value) in attributes {
        config.push_str(key);
        config.push('=');
        config.push_str(&escape_attribute_value(value));
        config.push(';');
    }
    if let Some(name) = name {
        config.push_str("HostNameInCertificate=");
        config.push_str(&escape_attribute_value(name));
        config.push(';');
    }
    if let Some(trace) = trace {
        config.push_str("DebugFlags=0x04;DumpFile=");
        config.push_str(&escape_attribute_value(
            trace.to_str().expect("UTF-8 private trace path"),
        ));
        config.push(';');
    }
    let options = ConnectionOptions {
        login_timeout_sec: Some(5),
        ..Default::default()
    };
    env.connect_with_connection_string(&config, options)
}

fn fixture_alias_settings(config: &str) -> Result<BTreeMap<String, &str>, &'static str> {
    let (mut active, mut global, mut found) = (false, false, false);
    let mut settings = BTreeMap::new();
    for raw in config.lines() {
        let line = raw.split(['#', ';']).next().unwrap_or_default().trim();
        if let Some(section) = line.strip_prefix('[') {
            let section = section
                .strip_suffix(']')
                .ok_or("invalid FreeTDS section")?
                .trim();
            active = section.eq_ignore_ascii_case(FIXTURE_ALIAS);
            global = section.eq_ignore_ascii_case("global");
            if active && std::mem::replace(&mut found, true) {
                return Err("duplicate FreeTDS fixture alias");
            }
        } else if (active || global) && !line.is_empty() {
            let (key, value) = line.split_once('=').ok_or("invalid FreeTDS setting")?;
            let key = key
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if key == "instance"
                || key == "dump file"
                || key == "dump file append"
                || key == "debug flags"
            {
                return Err(
                    "instance lookup and tracing overrides are excluded from the private fixture",
                );
            }
            if active && settings.insert(key, value.trim()).is_some() {
                return Err("duplicate FreeTDS fixture setting");
            }
        }
    }
    if !found {
        return Err("missing FreeTDS fixture alias");
    }
    Ok(settings)
}

fn assert_tls_alias(ca: &str) {
    if uses_microsoft_driver() {
        // Microsoft ODBC uses the isolated container's OpenSSL trust store.
        return;
    }
    let config = std::fs::read_to_string(required("FREETDSCONF"))
        .expect("read private FreeTDS configuration");
    let settings = fixture_alias_settings(&config).expect("unambiguous FreeTDS fixture alias");
    assert!(
        settings.get("ca file").copied() == Some(ca),
        "expected CA on active alias"
    );
    assert_eq!(settings.get("check certificate hostname"), Some(&"yes"));
}

fn gnutls_certificate_rejection(trace: &str) -> Option<CertificateRejection> {
    // GnuTLS sets the INVALID and SIGNER_NOT_FOUND bits for an unknown issuer.
    const UNKNOWN_SIGNER: u32 = (1 << 1) | (1 << 6);
    let mut reasons = trace.lines().filter_map(|line| {
        if line.ends_with("Certificate hostname does not match") {
            return Some(CertificateRejection::HostnameMismatch);
        }
        let (_, status) = line.rsplit_once("Certificate status: ")?;
        (status.trim().parse::<u32>().ok() == Some(UNKNOWN_SIGNER))
            .then_some(CertificateRejection::UnknownAuthority)
    });
    let reason = reasons.next()?;
    // FreeTDS can repeat one diagnostic during connection cleanup.
    reasons.all(|other| other == reason).then_some(reason)
}

fn require_certificate_rejection(
    env: &Environment,
    fixture: &Fixture,
    name: &str,
    expected: CertificateRejection,
) {
    if uses_microsoft_driver() {
        let Err(Error::Diagnostics { record, .. }) = connect(env, fixture, Some(name)) else {
            panic!("expected Microsoft ODBC to reject the fixture certificate");
        };
        assert_eq!(&record.state.0[..2], b"08");
        let message = record.to_string().to_ascii_lowercase();
        let rejected = match expected {
            CertificateRejection::HostnameMismatch => {
                message.contains("hostname mismatch")
                    || message.contains("subject name does not match")
            }
            CertificateRejection::UnknownAuthority => [
                "unable to get local issuer certificate",
                "self-signed certificate",
                "unable to verify the first certificate",
            ]
            .iter()
            .any(|reason| message.contains(reason)),
        };
        assert!(
            rejected,
            "expected Microsoft ODBC certificate reason {expected:?}"
        );
        println!("Microsoft ODBC certificate rejection: {expected:?}");
        return;
    }
    #[cfg(unix)]
    let scratch = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
    };
    #[cfg(not(unix))]
    let scratch = tempfile::tempdir();
    let scratch = scratch.expect("private FreeTDS error trace directory");
    let path = scratch.path().join("tls-errors.log");
    let Err(Error::Diagnostics { record, .. }) =
        connect_with_trace(env, fixture, Some(name), Some(&path))
    else {
        panic!("expected a connection error with a native certificate diagnostic");
    };
    assert_eq!(
        &record.state.0[..2],
        b"08",
        "certificate rejection must be a connection error"
    );
    let trace = std::fs::read_to_string(path).expect("FreeTDS produced a private error trace");
    let reason = gnutls_certificate_rejection(&trace);
    assert_eq!(
        reason.as_ref(),
        Some(&expected),
        "expected a specific FreeTDS certificate rejection"
    );
    println!(
        "certificate rejection: {expected:?} (ODBC SQLSTATE {})",
        String::from_utf8_lossy(&record.state.0)
    );
}

#[test]
fn connection_settings_are_scoped_to_the_actual_alias() {
    let settings = fixture_alias_settings(
        "[other]\nhost=127.0.0.1\nca file=unused.pem\n[d04_fixture]\nhost=remote\nport=1433\n",
    )
    .unwrap();
    assert_eq!(settings.get("host"), Some(&"remote"));
    assert!(!settings.contains_key("ca file"));
    assert!(fixture_alias_settings("[d04_fixture]\nport=1433\nPort=9999\n").is_err());
    assert!(
        fixture_alias_settings("[global]\ninstance=other\n[d04_fixture]\nport=1433\n").is_err()
    );
    assert!(
        fixture_alias_settings("[d04_fixture]\nhost=127.0.0.1\n[D04_FIXTURE]\nport=5099\n")
            .is_err()
    );
}

#[test]
fn certificate_rejection_requires_the_native_reason() {
    assert_eq!(
        gnutls_certificate_rejection("tls.c:443:Certificate status: 66\n"),
        Some(CertificateRejection::UnknownAuthority)
    );
    assert_eq!(
        gnutls_certificate_rejection("tls.c:463:Certificate hostname does not match\n"),
        Some(CertificateRejection::HostnameMismatch)
    );
    assert_eq!(
        gnutls_certificate_rejection("tls.c:443:Certificate status: 1026\n"),
        None
    );
    assert_eq!(
        gnutls_certificate_rejection("connection refused\nlogin failed\n"),
        None
    );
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
#[ignore = "requires the fixture's expected SQL Server product version"]
fn verifies_exact_fixture_version() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect ODBC fixture",
    );
    let version = first_column(
        &conn,
        "SELECT CAST(SERVERPROPERTY('ProductVersion') AS varchar(40))",
    );
    assert_eq!(version, required("D04_SQLSERVER_VERSION"));
    assert_eq!(first_column(&conn, "SELECT DB_NAME()"), fixture.database);
    println!(
        "verified SQL Server {version} on loopback port {}",
        fixture.port
    );
}

#[test]
#[ignore = "requires the disposable SQL Server fixture with FreeTDS configured to trust its CA"]
fn rejects_wrong_tls_hostname() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let ca = fixture.ca.as_deref().expect("TLS fixture CA required");
    assert_tls_alias(ca);
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, Some(name)),
        "connect with verified TLS",
    );
    assert_eq!(first_column(&conn, "SELECT DB_NAME()"), fixture.database);
    require_certificate_rejection(
        &env,
        &fixture,
        "wrong.fixture.invalid",
        CertificateRejection::HostnameMismatch,
    );
    let absent_login = Fixture {
        user: "d04_absent_certificate_probe".to_owned(),
        ..fixture.clone()
    };
    let Err(Error::Diagnostics { record, .. }) = connect(&env, &absent_login, Some(name)) else {
        panic!("expected the absent probe login to fail with an ODBC diagnostic");
    };
    assert_eq!(record.native_error, 18456);
    println!(
        "separate authentication control: SQL Server 18456, ODBC SQLSTATE {}",
        String::from_utf8_lossy(&record.state.0)
    );
}

#[test]
#[ignore = "requires the disposable TLS fixture and a separate DMV observer"]
fn verifies_encryption_on_ordinary_probe_session() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let ca = fixture.ca.as_deref().expect("TLS fixture CA required");
    assert_tls_alias(ca);
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, Some(name)),
        "connect with verified TLS",
    );
    assert_eq!(first_column(&conn, "SELECT DB_NAME()"), fixture.database);
    let session: i16 = first_column(&conn, "SELECT @@SPID")
        .parse()
        .expect("ordinary fixture SPID");
    let observer = fixture.observer().map(|observer| {
        checked(
            connect(&env, &observer, Some(name)),
            "connect read-only DMV observer",
        )
    });
    let lookup_conn = observer.as_ref().unwrap_or(&conn);
    let mut cursor = checked(
        lookup_conn.execute(&format!("{ENCRYPTION_LOOKUP}?"), &session, Some(5)),
        "lookup ordinary probe session",
    )
    .expect("expected DMV result");
    let mut row = checked(cursor.next_row(), "read server encryption state")
        .expect("ordinary probe connection is visible to the observer");
    assert_eq!(text(&mut row, 1).as_deref(), Some("TRUE"));
    assert_eq!(first_column(&conn, "SELECT @@SPID"), session.to_string());
    println!("ordinary probe SPID {session} observed with native TCP encrypt_option=TRUE");
}

#[test]
#[ignore = "run separately with FREETDSCONF pointing to an untrusted CA"]
fn rejects_untrusted_tls_certificate() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    assert_tls_alias("system");
    let env = checked(Environment::new(), "create ODBC environment");
    require_certificate_rejection(&env, &fixture, name, CertificateRejection::UnknownAuthority);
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
    let decimal = text(&mut row, 5).expect("non-null DECIMAL(38,38)");
    assert_eq!(
        decimal.strip_prefix('0').unwrap_or(&decimal),
        ".99999999999999999999999999999999999999"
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
    assert_eq!(
        prefix.indicator(),
        odbc_api::buffers::Indicator::Length(common::LOB_BYTES)
    );
    let growth = common::peak_resident_kib().saturating_sub(before);
    println!(
        "32 MiB VARBINARY(MAX) with a 128-byte SQLGetData buffer peak resident growth: {growth} KiB"
    );
    assert!(
        growth < common::LOB_BYTES / 2048,
        "native decoder materialized the LOB"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run in a fresh process against the disposable fixture to measure native UTF-16 LOB memory"]
fn bounds_native_utf16_lob_through_result_set_transition() {
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect ODBC fixture",
    );
    let before = common::peak_resident_kib();
    let mut cursor = checked(
        conn.execute(
            "SELECT REPLICATE(CAST(N'汉' AS nvarchar(max)), 16777216); SELECT 73",
            (),
            Some(15),
        ),
        "submit Unicode LOB fixture",
    )
    .expect("expected Unicode result set");
    {
        let mut row = checked(cursor.next_row(), "fetch Unicode LOB row").unwrap();
        let mut prefix = odbc_api::parameter::VarWCharArray::<65>::NULL;
        checked(row.get_data(1, &mut prefix), "read bounded UTF-16 prefix");
        assert_eq!(prefix.as_slice(), Some(&[0x6c49; 64][..]));
        assert!(!prefix.is_complete());
        assert_eq!(
            prefix.indicator(),
            odbc_api::buffers::Indicator::Length(common::LOB_BYTES)
        );
    }
    let mut next = checked(cursor.more_results(), "discard unread Unicode LOB").unwrap();
    let mut row = checked(next.next_row(), "fetch following result set").unwrap();
    assert_eq!(text(&mut row, 1).as_deref(), Some("73"));
    let growth = common::peak_resident_kib().saturating_sub(before);
    println!(
        "32 MiB NVARCHAR(MAX), explicit truncation and next result set: peak growth {growth} KiB"
    );
    assert!(growth < common::LOB_BYTES / 2048);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run in a fresh process against the disposable fixture to test SQL_ATTR_MAX_LENGTH"]
fn max_length_must_bound_native_decode_after_user_textsize() {
    use odbc_api::{handles::Record, parameter::VarBinaryArray};
    use odbc_sys::{SQLGetStmtAttr, SQLSetStmtAttr, StatementAttribute};

    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    let mut stmt = checked(conn.preallocate(), "allocate statement");
    let handle = stmt.as_stmt_ref().as_sys();
    let mut effective = usize::MAX;
    // The statement is live and idle. MaxLength is an integer-valued statement attribute.
    let set = unsafe {
        SQLSetStmtAttr(
            handle,
            StatementAttribute::MaxLength,
            std::ptr::without_provenance_mut(128),
            0,
        )
    };
    let mut diagnostic = Record::default();
    let state = diagnostic
        .fill_from(&stmt.as_stmt_ref(), 1)
        .then(|| String::from_utf8_lossy(&diagnostic.state.0));
    // SQLGetStmtAttr writes a SQLULEN for MaxLength. `effective` has that layout.
    let get = unsafe {
        SQLGetStmtAttr(
            handle,
            StatementAttribute::MaxLength,
            (&raw mut effective).cast(),
            0,
            std::ptr::null_mut(),
        )
    };
    println!(
        "SQL_ATTR_MAX_LENGTH set={set:?} SQLSTATE={state:?} get={get:?} effective={effective}"
    );
    assert_eq!(get, SqlReturn::SUCCESS);

    let before = common::peak_resident_kib();
    let sql = format!("SET TEXTSIZE 2147483647; {}", common::LOB_QUERY);
    let mut cursor = checked(
        stmt.execute(&sql, ()),
        "submit user batch with TEXTSIZE override",
    )
    .expect("expected LOB result set");
    let mut row =
        checked(cursor.next_row(), "fetch overridden native LOB").expect("expected LOB row");
    let mut prefix = VarBinaryArray::<128>::NULL;
    checked(row.get_data(1, &mut prefix), "read LOB prefix");
    assert_eq!(prefix.as_bytes(), Some(&[b'x'; 128][..]));
    let growth = common::peak_resident_kib().saturating_sub(before);
    println!(
        "after user SET TEXTSIZE: prefix complete={}, indicator={:?}, peak growth={growth} KiB",
        prefix.is_complete(),
        prefix.indicator()
    );
    assert!(
        matches!(set, SqlReturn::SUCCESS | SqlReturn::SUCCESS_WITH_INFO)
            && effective == 128
            && !prefix.is_complete()
            && growth < common::LOB_BYTES / 2048,
        "SQL_ATTR_MAX_LENGTH did not provide explicit truncation with a native allocation bound"
    );
}

#[test]
#[ignore = "requires Proxy's disposable SQL Server fixture and FreeTDS"]
fn textsize_silently_changes_the_reported_field_length() {
    use odbc_api::parameter::VarBinaryArray;
    let fixture = Fixture::load();
    let env = checked(Environment::new(), "create ODBC environment");
    let conn = checked(
        connect(&env, &fixture, fixture.tls_name.as_deref()),
        "connect FreeTDS fixture",
    );
    let query = "DECLARE @payload varbinary(max)=CONVERT(varbinary(max),REPLICATE('x',1024)); SELECT CAST(DATALENGTH(@payload) AS int), @payload;";
    for (limit, reported, complete) in [(128, 128, true), (2147483647, 1024, false)] {
        let batch = format!("SET NOCOUNT ON; SET TEXTSIZE {limit}; {query}");
        let mut cursor = checked(
            conn.execute(&batch, (), Some(5)),
            "run TEXTSIZE observation",
        )
        .expect("expected row cursor");
        let mut row =
            checked(cursor.next_row(), "read TEXTSIZE observation").expect("expected one row");
        let mut native_length = 0i32;
        checked(
            row.get_data(1, &mut native_length),
            "decode source value size",
        );
        assert_eq!(native_length, 1024);
        let mut prefix = VarBinaryArray::<128>::NULL;
        checked(
            row.get_data(2, &mut prefix),
            "read prefix under TEXTSIZE setting",
        );
        assert_eq!(prefix.is_complete(), complete);
        assert_eq!(
            prefix.indicator(),
            odbc_api::buffers::Indicator::Length(reported)
        );
        println!(
            "TEXTSIZE={limit}, source bytes={native_length}, reported bytes={reported}, complete={complete}"
        );
    }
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
