//! Opt-in MCP acceptance against Proxy's isolated SQL Server fixture and ODBC 18.
#![cfg(feature = "odbc18")]

#[path = "support/profile_access.rs"]
mod profile_access;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqarvo_common::{ErrorCode, QueryId};
use sqarvo_connection::SessionManager;
use sqarvo_driver_api::{ConnectionParams, DriverId, ExecuteRequest, Secret, TlsMode, Value};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{ConnectionProfile, CredentialStore, MemoryCredentialStore};
use sqarvo_mcp::access::AccessService;
use sqarvo_mcp::tools::{query, schema};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const READ_ONLY: &str = "d04_mcp_ro";
const WRITABLE: &str = "d04_mcp_rw";
const DENIED_TABLE_DATABASE: &str = "d04_mcp_ro_no_select";

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("fixture variable {name} is required"))
}

fn save_profile(
    access: &profile_access::TestAccess,
    params: &ConnectionParams,
    database: &str,
) -> String {
    access
        .store
        .save(
            ConnectionProfile {
                profile_id: Uuid::nil(),
                revision: 0,
                name: database.to_owned(),
                display_name: None,
                params: ConnectionParams {
                    database: Some(database.to_owned()),
                    ..params.clone()
                },
                file_path: String::new(),
                last_used: None,
            },
            None,
        )
        .expect("save temporary SQL Server MCP profile")
        .profile_id
        .to_string()
}

async fn check_metadata(access: &AccessService, ro: &str, rw: &str) {
    let mut databases = schema::ListDatabasesParams {
        connection_alias: ro.into(),
        page_size: 1,
        page_token: None,
    };
    let mut seen = Vec::new();
    for _ in 0..32 {
        let page = schema::list_databases(access, &databases).await.unwrap();
        seen.extend(page.databases.into_iter().map(|database| database.name));
        databases.page_token = page.next_page_token;
        if databases.page_token.is_none() {
            break;
        }
    }
    assert!(seen.iter().any(|name| name == READ_ONLY));
    assert!(seen.iter().any(|name| name == WRITABLE));

    let mut scopes = schema::DatabaseSchemaParams {
        connection_alias: ro.into(),
        database: READ_ONLY.into(),
        page_size: 1,
        ..schema::DatabaseSchemaParams::default()
    };
    let mut found = Vec::new();
    for _ in 0..32 {
        let page = schema::get_database_schema(access, &scopes).await.unwrap();
        assert!(page.objects.iter().all(|object| object.kind == "schema"));
        found.extend(page.objects.into_iter().map(|object| object.name));
        scopes.page_token = page.next_page_token;
        if scopes.page_token.is_none() {
            break;
        }
    }
    assert!(found.iter().any(|name| name == "mcp_a"));
    assert!(found.iter().any(|name| name == "mcp_b"));

    let tables = schema::list_tables(
        access,
        &schema::ListTablesParams {
            connection_alias: rw.into(),
            database: WRITABLE.into(),
            schema: "mcp_b".into(),
        },
    )
    .await
    .unwrap();
    assert!(tables.tables.iter().any(|table| table.name == "entries"));
    let ddl = schema::get_table_ddl(
        access,
        &schema::DescribeTableParams {
            connection_alias: rw.into(),
            database: WRITABLE.into(),
            schema: "mcp_b".into(),
            table: "entries".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(ddl.source, "synthesized");
    let mut target = schema::DescribeTableParams {
        connection_alias: ro.into(),
        database: READ_ONLY.into(),
        schema: "mcp_b".into(),
        table: "entries".into(),
    };
    let structure = schema::describe_table(access, &target).await.unwrap();
    assert_eq!(structure.columns.len(), 1);
    // Reuse the same authorized profile while addressing the other database.
    target.database = WRITABLE.into();
    let structure = schema::describe_table(access, &target).await.unwrap();
    assert!(
        structure
            .columns
            .iter()
            .any(|column| column.name == "rw_only")
    );
}

async fn check_readonly(access: &AccessService, ro: &str) {
    let mut params = query::ExecuteReadonlyQueryParams {
        connection_alias: ro.into(),
        database: READ_ONLY.into(),
        sql: "SELECT id FROM mcp_a.entries".into(),
    };
    let result = query::execute_readonly_query(access, &params)
        .await
        .unwrap();
    assert_eq!(result.output.rows, [[json!(11)]]);
    params.database = WRITABLE.into();
    assert_eq!(
        query::execute_readonly_query(access, &params)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::MCP_READONLY_VIOLATION
    );
    params.database = "d04_mcp_missing".into();
    assert_eq!(
        query::execute_readonly_query(access, &params)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::METADATA_OBJECT_NOT_FOUND
    );

    let mut sample = query::GetTableSampleParams {
        connection_alias: ro.into(),
        database: READ_ONLY.into(),
        schema: "mcp_b".into(),
        table: "entries".into(),
        limit: 1,
    };
    assert_eq!(
        query::get_table_sample(access, &sample).await.unwrap().rows,
        [[json!(22)]]
    );
    sample.table = "computed".into();
    sample.schema = "mcp_a".into();
    assert_eq!(
        query::get_table_sample(access, &sample)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::MCP_READONLY_VIOLATION
    );
}

async fn check_native_cancel(
    access: &AccessService,
    ro: &str,
    observer: &sqarvo_connection::SessionHandle,
) {
    let query = query::ExecuteReadonlyQueryParams {
        connection_alias: ro.into(), database: READ_ONLY.into(),
        sql: "SELECT COUNT_BIG(*) AS d04_mcp_cancel FROM mcp_a.work a INNER JOIN mcp_a.work b ON a.id >= b.id INNER JOIN mcp_a.work c ON b.id >= c.id".into(),
    };
    let previous: Vec<_> = access
        .session_manager()
        .list()
        .await
        .into_iter()
        .map(|session| session.connection_id)
        .collect();
    let token = CancellationToken::new();
    let cancel = || token.cancelled();
    let running = query::execute_readonly_query_with_cancel(access, &query, &cancel);
    tokio::pin!(running);
    let wait_for_select = async {
        let probe = "SELECT COUNT_BIG(*) FROM sys.dm_exec_requests AS r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) AS t WHERE r.session_id <> @@SPID AND t.text LIKE N'%AS d04_mcp_cancel%'";
        loop {
            if matches!(scalar(observer, probe).await, Value::Int(n) if n > 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    };
    tokio::select! {
        result = &mut running => panic!("the fixture query completed before native observation: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(4), wait_for_select) => result.expect("observe the active native SELECT"),
    }
    token.cancel();
    assert_eq!(
        running.await.unwrap_err().code(),
        ErrorCode::QUERY_CANCELLED
    );
    let result = query::execute_readonly_query(
        access,
        &query::ExecuteReadonlyQueryParams {
            connection_alias: ro.into(),
            database: READ_ONLY.into(),
            sql: "SELECT 7".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(result.output.rows, [[json!(7)]]);
    let current = access.session_manager().list().await;
    let retired: Vec<_> = previous
        .iter()
        .filter(|id| !current.iter().any(|session| session.connection_id == **id))
        .collect();
    assert_eq!(retired.len(), 1);
    assert_eq!(
        access
            .session_manager()
            .disconnect(retired[0])
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SESSION_NOT_FOUND
    );
}

async fn scalar(handle: &sqarvo_connection::SessionHandle, sql: &str) -> Value {
    let id = QueryId::new();
    let result = handle
        .execute(ExecuteRequest {
            query_id: id,
            sql: sql.into(),
            max_rows: Some(1),
            timeout: Some(Duration::from_secs(2)),
        })
        .await
        .unwrap();
    handle.close_query(&id).await.unwrap();
    result.first_batch.unwrap().rows[0][0].value.clone()
}

#[tokio::test]
#[ignore = "requires the disposable D04 SQL Server MCP fixture and ODBC 18"]
async fn sqlserver_mcp_live() {
    let port = required("D04_SQLSERVER_PORT")
        .parse::<u16>()
        .expect("fixture loopback port");
    let reference = format!("sqarvo:conn/{}", Uuid::new_v4());
    let credentials = Arc::new(MemoryCredentialStore::new());
    credentials
        .set(&reference, &Secret::new(required("D04_SQLSERVER_PASSWORD")))
        .unwrap();
    let params = ConnectionParams {
        driver_id: DriverId::new("sqlserver").unwrap(),
        host: "127.0.0.1".into(),
        port,
        database: Some(WRITABLE.into()),
        username: Some(required("D04_SQLSERVER_USER")),
        credential_ref: Some(reference),
        tls: TlsMode::VerifyFull,
        tls_server_name: std::env::var("D04_SQLSERVER_TLS_NAME").ok(),
        properties: BTreeMap::new(),
    };
    let registry = Arc::new(DriverRegistry::with_odbc18());
    let manager = Arc::new(SessionManager::with_credential_store(
        registry.clone(),
        credentials.clone(),
    ));
    let access = profile_access::service(
        sqarvo_mcp::config::parse("{}").unwrap().validate().unwrap(),
        manager,
    );
    let ro = save_profile(&access, &params, READ_ONLY);
    let rw = save_profile(&access, &params, WRITABLE);
    let observer = SessionManager::with_credential_store(registry, credentials.clone());
    let connection = observer
        .connect("D04 fixture observer", params.clone())
        .await
        .unwrap();
    let handle = observer.acquire(&connection.session_id).await.unwrap();
    let Value::Text(version) = scalar(
        &handle,
        "SELECT CONVERT(nvarchar(128), SERVERPROPERTY('ProductVersion'))",
    )
    .await
    else {
        panic!("SQL Server did not return a product version");
    };
    eprintln!("D04 SQL Server fixture product version {version}");
    if let Ok(expected) = std::env::var("D04_SQLSERVER_VERSION") {
        assert_eq!(version, expected);
    }
    check_metadata(&access, &ro, &rw).await;
    check_readonly(&access, &ro).await;
    check_native_cancel(&access, &ro, &handle).await;
    if let Ok(password) = std::env::var("D04_SQLSERVER_DENIED_PASSWORD") {
        let reference = format!("sqarvo:conn/{}", Uuid::new_v4());
        credentials.set(&reference, &Secret::new(password)).unwrap();
        let denied = ConnectionParams {
            database: Some(DENIED_TABLE_DATABASE.into()),
            username: Some("d04_mcp_no_select".into()),
            credential_ref: Some(reference),
            ..params
        };
        let profile = save_profile(&access, &denied, DENIED_TABLE_DATABASE);
        let connection = observer
            .connect("D04 permissions fixture", denied)
            .await
            .unwrap();
        let handle = observer.acquire(&connection.session_id).await.unwrap();
        assert_eq!(
            scalar(&handle,
                "SELECT CASE WHEN HAS_PERMS_BY_NAME(DB_NAME(),'DATABASE','ALTER ANY SECURITY POLICY')=1
                        AND OBJECT_ID(N'mcp_a.entries','U') IS NOT NULL
                        AND HAS_PERMS_BY_NAME(N'mcp_a.entries','OBJECT','SELECT')=0 THEN 1 ELSE 0 END"
            ).await,
            Value::Int(1),
        );
        let response = query::execute_readonly_query(
            &access,
            &query::ExecuteReadonlyQueryParams {
                connection_alias: profile,
                database: DENIED_TABLE_DATABASE.into(),
                sql: "SELECT id FROM mcp_a.entries".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(response.code(), ErrorCode::METADATA_PERMISSION_DENIED);
        observer
            .disconnect(&connection.connection_id)
            .await
            .unwrap();
        eprintln!(
            "SQL Server denied SELECT on a visible test table with complete policy visibility"
        );
    }
    observer
        .disconnect(&connection.connection_id)
        .await
        .unwrap();
    access.close_all().await;
}
