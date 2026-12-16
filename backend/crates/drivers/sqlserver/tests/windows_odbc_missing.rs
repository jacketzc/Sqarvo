//! Windows Driver SPI check for a machine without Microsoft ODBC Driver 18.
#![cfg(all(windows, feature = "odbc18"))]

use sqarvo_common::{ErrorCategory, ErrorCode};
use sqarvo_driver_api::{ConnectionParams, Driver, DriverId, Secret, TlsMode};
use sqarvo_driver_sqlserver::SqlServerDriver;

#[tokio::test]
#[ignore = "requires a Windows host without ODBC Driver 18 for SQL Server"]
async fn missing_driver_18_is_unavailable() {
    let environment = odbc_api::Environment::new().expect("initialize Windows ODBC Driver Manager");
    let installed = environment
        .drivers()
        .expect("enumerate Windows ODBC drivers");
    assert!(
        !installed.iter().any(|driver| driver
            .description
            .eq_ignore_ascii_case("ODBC Driver 18 for SQL Server")),
        "test requires ODBC Driver 18 to be absent"
    );

    let driver = SqlServerDriver::new();
    let params = ConnectionParams {
        driver_id: DriverId::new("sqlserver").unwrap(),
        host: "127.0.0.1".into(),
        port: 1,
        database: None,
        username: Some("synthetic_odbc_user".into()),
        credential_ref: None,
        tls: TlsMode::VerifyFull,
        tls_server_name: None,
        properties: std::collections::BTreeMap::new(),
    };
    let secret = Secret::new("synthetic_odbc_password".to_owned());
    let test_error = driver
        .test_connection(&params, Some(&secret))
        .await
        .expect_err("test_connection must fail before connecting");
    let connect_error = driver
        .connect(&params, Some(&secret))
        .await
        .err()
        .expect("connect must fail before opening a session");

    for error in [test_error, connect_error] {
        assert_eq!(error.category(), ErrorCategory::Unavailable);
        assert_eq!(
            error.code(),
            ErrorCode::from_static("sqlserver.odbc_missing")
        );
        assert_eq!(
            error.message(),
            "Microsoft ODBC Driver 18 for SQL Server is unavailable"
        );
    }
}
