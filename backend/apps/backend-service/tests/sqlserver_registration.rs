//! Backend service coverage for the built-in SQL Server driver.

#![cfg(all(feature = "odbc18", target_os = "linux"))]

use std::{env, fs, sync::Arc};

use sqarvo_connection::SessionManager;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{CredentialStore, MemoryCredentialStore, Secret};
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::Services;
use sqarvo_rpc_server::proto::common::v1::Empty;
use sqarvo_rpc_server::proto::common::v1::column_value::Value;
use sqarvo_rpc_server::proto::services::v1::connection_service_server::ConnectionService;
use sqarvo_rpc_server::proto::services::v1::query_service_server::QueryService;
use sqarvo_rpc_server::proto::services::v1::system_service_server::SystemService;
use sqarvo_rpc_server::proto::services::v1::{
    ConnectRequest, ConnectResponse, ConnectionParams, DisconnectRequest, ExecuteQueryRequest,
    GetSessionContextRequest, TestConnectionRequest, TlsMode,
};
use tokio::process::Command;
use tonic::Request;

const CAPABILITIES: &[&str] = &[
    "transactions",
    "query_cancellation",
    "streaming_results",
    "multiple_statements",
    "ddl_generation",
    "server_side_pagination",
    "catalogs",
    "schemas",
    "row_editing",
    "parameterized_statements",
    "table_browse_sort_filter_total",
    "session_context",
    "session_catalog_switch",
    "metadata_functions",
    "metadata_procedures",
];

fn services(password: String) -> (Services, ConnectionParams) {
    let credential_ref = "sqarvo:conn/3f9a1c4e-7b2d-4a6f-9c11-0d2b8e5a71f4";
    let credentials = Arc::new(MemoryCredentialStore::new());
    credentials
        .set(credential_ref, &Secret::new(password))
        .unwrap();
    let registry = Arc::new(DriverRegistry::with_odbc18());
    let sessions = Arc::new(SessionManager::with_credential_store(
        Arc::clone(&registry),
        credentials.clone(),
    ));
    let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
    (
        Services::new(sessions, registry, queries, credentials),
        ConnectionParams {
            driver_id: "sqlserver".to_owned(),
            host: "127.0.0.1".to_owned(),
            credential_ref: credential_ref.to_owned(),
            tls_mode: TlsMode::VerifyFull.into(),
            ..ConnectionParams::default()
        },
    )
}

async fn advertised_capabilities(services: &Services) -> Vec<String> {
    let drivers = services
        .system
        .list_drivers(Request::new(Empty {}))
        .await
        .unwrap()
        .into_inner()
        .drivers;
    let ids: Vec<_> = drivers
        .iter()
        .map(|driver| driver.driver_id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["mariadb", "mysql", "postgresql", "sqlite", "sqlserver"]
    );
    let sqlserver = drivers.last().unwrap();
    assert_eq!(sqlserver.supported_databases[0].name, "SQL Server");
    assert_eq!(sqlserver.capabilities, CAPABILITIES);
    sqlserver.capabilities.clone()
}

async fn connect(
    services: &Services,
    params: ConnectionParams,
) -> Result<ConnectResponse, tonic::Status> {
    services
        .connection
        .connect(Request::new(ConnectRequest {
            params: Some(params),
            display_name: "D04 backend fixture".to_owned(),
            ..ConnectRequest::default()
        }))
        .await
        .map(tonic::Response::into_inner)
}

#[tokio::test]
async fn sqlserver_is_advertised_before_a_connection() {
    let (services, _) = services("disposable-placeholder".to_owned());
    advertised_capabilities(&services).await;
}

#[tokio::test]
async fn missing_odbc18_is_local_to_sqlserver_connections() {
    const FIXTURE: &str = "SQARVO_TEST_ODBC_MISSING_LIBRARY";
    if let Ok(library) = env::var(FIXTURE) {
        assert_missing_odbc18_is_local(&library).await;
        return;
    }

    // unixODBC reads process-wide configuration. Give each case its own test process and
    // temporary registry so it works on hosts with or without a real Driver 18 installation.
    for case in ["unregistered", "absolute", "bare"] {
        let config_dir = tempfile::tempdir().unwrap();
        let fixture_id = config_dir.path().file_name().unwrap().to_string_lossy();
        let library = format!("libd04-missing-{fixture_id}.so");
        let driver = match case {
            "unregistered" => String::new(),
            "absolute" => config_dir.path().join(&library).display().to_string(),
            _ => library.clone(),
        };
        let config = if driver.is_empty() {
            String::new()
        } else {
            format!("[ODBC Driver 18 for SQL Server]\nDriver={driver}\n")
        };
        fs::write(config_dir.path().join("odbcinst.ini"), config).unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "missing_odbc18_is_local_to_sqlserver_connections",
            ])
            .env(FIXTURE, &library)
            .env("ODBCSYSINI", config_dir.path())
            .env("ODBCINSTINI", "odbcinst.ini")
            .env("ODBCINI", config_dir.path().join("odbc.ini"))
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{case} Driver 18 fixture failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{case}: SQL Server dependency error and SQLite isolation verified");
    }
}

async fn assert_missing_odbc18_is_local(library: &str) {
    const PASSWORD: &str = "disposable-placeholder";
    let (services, mut params) = services(PASSWORD.to_owned());
    advertised_capabilities(&services).await;
    params.port = 1;
    "d04-synthetic-user".clone_into(&mut params.username);

    let sqlite = connect(
        &services,
        ConnectionParams {
            driver_id: "sqlite".to_owned(),
            host: ":memory:".to_owned(),
            ..ConnectionParams::default()
        },
    )
    .await
    .unwrap();
    let test_error = services
        .connection
        .test_connection(Request::new(TestConnectionRequest {
            params: Some(params.clone()),
        }))
        .await
        .unwrap_err();
    let connect_error = connect(&services, params).await.unwrap_err();
    for error in [test_error, connect_error] {
        assert_eq!(error.code(), tonic::Code::Unavailable);
        assert_eq!(
            error
                .metadata()
                .get(sqarvo_rpc_server::error::ERROR_CODE_METADATA_KEY)
                .unwrap(),
            "sqlserver.odbc_missing"
        );
        assert_eq!(
            error.message(),
            "Microsoft ODBC Driver 18 for SQL Server is unavailable"
        );
        let error = format!("{error:?}");
        assert!(!error.contains(PASSWORD));
        assert!(!error.contains(library));
    }
    let result = services
        .query
        .execute(Request::new(ExecuteQueryRequest {
            session_id: sqlite.session_id.clone(),
            sql: "SELECT 1".to_owned(),
            ..ExecuteQueryRequest::default()
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(result.rows[0].values[0].value, Some(Value::Int64Value(1)));
    let sessions = services
        .connection
        .list_sessions(Request::new(Empty {}))
        .await
        .unwrap()
        .into_inner()
        .sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].connection_id, sqlite.connection_id);
    assert_eq!(sessions[0].driver_id, "sqlite");
    services
        .connection
        .disconnect(Request::new(DisconnectRequest {
            connection_id: sqlite.connection_id,
        }))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Run against the isolated D04 Microsoft ODBC 18 fixture"]
async fn sqlserver_session_propagates_advertised_capabilities() {
    fn required(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("fixture variable {name} is required"))
    }

    let (services, mut params) = services(required("D04_SQLSERVER_PASSWORD"));
    let advertised = advertised_capabilities(&services).await;
    params.port = required("D04_SQLSERVER_PORT").parse().unwrap();
    params.username = required("D04_SQLSERVER_USER");
    params.database = required("D04_SQLSERVER_DATABASE");
    params.tls_server_name = std::env::var("D04_SQLSERVER_TLS_NAME").unwrap_or_default();
    let report = services
        .connection
        .test_connection(Request::new(TestConnectionRequest {
            params: Some(params.clone()),
        }))
        .await
        .unwrap()
        .into_inner();
    assert!(report.reachable);
    assert_eq!(report.server_version, required("D04_SQLSERVER_VERSION"));

    let connected = connect(&services, params.clone()).await.unwrap();
    assert_eq!(connected.driver_id, "sqlserver");
    assert_eq!(connected.capabilities, advertised);
    let listed = services
        .connection
        .list_sessions(Request::new(Empty {}))
        .await
        .unwrap()
        .into_inner()
        .sessions;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, connected.session_id);
    assert_eq!(listed[0].capabilities, advertised);
    let context = services
        .connection
        .get_session_context(Request::new(GetSessionContextRequest {
            session_id: connected.session_id,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(context.default_catalog, params.database);
    services
        .connection
        .disconnect(Request::new(DisconnectRequest {
            connection_id: connected.connection_id,
        }))
        .await
        .unwrap();
}
