use oracle::{InitParams, Version};
use sqarvo_common::QueryId;
use sqarvo_driver_api::{Cell, ConnectionParams, ExecuteRequest, TlsMode, Value};
use sqarvo_drivers::DriverRegistry;

#[tokio::test]
async fn missing_client_does_not_disable_builtin_drivers() {
    assert!(!InitParams::is_initialized());
    let registry = DriverRegistry::with_builtin_drivers();
    let sqlite_id = "sqlite".parse().expect("SQLite driver ID");
    let mariadb_id = "mariadb".parse().expect("MariaDB driver ID");
    let sqlite = registry.get(&sqlite_id).expect("built-in SQLite driver");
    let directory = tempfile::tempdir().expect("temporary fixture directory");
    let params = ConnectionParams {
        driver_id: sqlite_id,
        host: directory.path().join("isolation.db").display().to_string(),
        port: 0,
        database: None,
        username: None,
        credential_ref: None,
        tls: TlsMode::Unspecified,
        tls_server_name: None,
        properties: Default::default(),
    };
    let session = sqlite
        .connect(&params, None)
        .await
        .expect("open SQLite fixture");
    assert!(!InitParams::is_initialized());

    let empty_lib_dir = tempfile::tempdir().expect("empty OCI library directory");
    let mut client = InitParams::new();
    client
        .oracle_client_lib_dir(empty_lib_dir.path())
        .expect("set OCI library directory");
    for _ in 0..2 {
        let error = client
            .init()
            .expect_err("OCI lookup in the fixture must fail");
        assert_eq!(error.dpi_code(), Some(1047));
        assert!(!InitParams::is_initialized());
    }
    println!("DPI-1047 on both attempts; Oracle context remains uninitialized");

    let result = session
        .execute(ExecuteRequest {
            query_id: QueryId::new(),
            sql: "SELECT 42".to_owned(),
            max_rows: None,
            timeout: None,
        })
        .await
        .expect("query SQLite after Oracle initialization failure");
    assert_eq!(
        result.first_batch.expect("SQLite rows").rows,
        vec![vec![Cell::new(Value::Int(42))]]
    );
    session.close().await.expect("close SQLite fixture");
    assert!(registry.get(&mariadb_id).is_some());
    assert!(
        registry
            .get(&"oracle".parse().expect("Oracle driver ID"))
            .is_none()
    );
}

#[test]
#[ignore = "run in a process with no Oracle Client on its default search path"]
fn default_search_path_reports_missing_client() {
    assert!(!InitParams::is_initialized());
    let error = Version::client().expect_err("Oracle Client must be absent");
    assert_eq!(error.dpi_code(), Some(1047));
    println!("default Oracle Client lookup returned DPI-1047");
}
