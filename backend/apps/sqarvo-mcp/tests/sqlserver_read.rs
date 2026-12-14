//! Exercise the SQL Server MCP route with a synthetic SPI and a temporary shared profile.

#[path = "support/profile_access.rs"]
mod profile_access;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

use async_trait::async_trait;
use sqarvo_common::{Error, ErrorCode, QueryId, Result, SessionId};
use sqarvo_connection::SessionManager;
use sqarvo_driver_api::metadata::{DescribedColumn, MetadataRead};
use sqarvo_driver_api::{
    Capabilities, Cell, ColumnDefault, ColumnMeta, ColumnType, ConnectionParams,
    ConnectionTestReport, Driver, DriverDescriptor, DriverId, DriverSession, ExecuteRequest,
    ExecutionStart, MetadataProvider, ObjectFilter, ObjectKind, ObjectNode, ObjectRef, Page,
    PageRequest, PrimaryKey, QualifiedName, ResultBatch, Secret, StatementSummary, TlsMode, Value,
};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{ConnectionProfile, McpAccessPolicy};
use sqarvo_mcp::access::OperationType;
use sqarvo_mcp::tools::{explain, query, schema};

struct FixtureDriver {
    descriptor: DriverDescriptor,
    session: Arc<FixtureSession>,
}

#[async_trait]
impl Driver for FixtureDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        _: &ConnectionParams,
        _: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        Err(Error::internal(
            "connection probing is outside this fixture",
        ))
    }

    async fn connect(
        &self,
        _: &ConnectionParams,
        _: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        let native = Arc::clone(&self.session.native);
        if native.login.armed.swap(false, Ordering::Relaxed) {
            // Like ODBC, the started handshake can outlive its waiting future.
            tokio::spawn(async move { native.login.wait().await })
                .await
                .unwrap();
        }
        Ok(Box::new(FixtureSession {
            id: SessionId::new(),
            retiring: Arc::default(),
            ..(*self.session).clone()
        }))
    }
}

#[derive(Clone)]
struct FixtureSession {
    id: SessionId,
    proof: Arc<AtomicI64>,
    calls: Arc<Mutex<Vec<String>>>,
    pending_proof: Arc<Notify>,
    metadata: Arc<MetadataGate>,
    native: Arc<NativeGate>,
    retiring: Arc<AtomicBool>,
}

#[derive(Default)]
struct PausedOperation {
    armed: AtomicBool,
    entered: Notify,
    proceed: Notify,
}

impl PausedOperation {
    async fn wait(&self) {
        self.entered.notify_one();
        self.proceed.notified().await;
    }
}

#[derive(Default)]
struct NativeGate {
    login: PausedOperation,
    execute: PausedOperation,
    close: PausedOperation,
    stale_query: AtomicBool,
    stream_query: AtomicBool,
    fetch_entered: Notify,
    fetching: Mutex<Option<QueryId>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MetadataStage {
    Child,
    Definition,
}

#[derive(Default)]
struct MetadataGate {
    block: Mutex<Option<MetadataStage>>,
    entered: Notify,
    active: Mutex<Option<(QueryId, oneshot::Sender<()>)>>,
    trace: Mutex<Vec<(MetadataStage, QueryId)>>,
}

impl MetadataGate {
    async fn read(&self, stage: MetadataStage, read: &MetadataRead) -> Result<()> {
        self.trace.lock().unwrap().push((stage, read.id()));
        let block = *self.block.lock().unwrap() == Some(stage);
        if block {
            let (send, recv) = oneshot::channel();
            *self.active.lock().unwrap() = Some((read.id(), send));
            self.entered.notify_one();
            recv.await
                .map_err(|_| Error::internal("Fixture interrupt was dropped"))?;
            if !read.is_cancelled() {
                return Err(Error::internal("MCP did not cancel the metadata request"));
            }
            return Err(Error::new(
                ErrorCode::QUERY_CANCELLED,
                sqarvo_common::ErrorCategory::Cancelled,
                "Fixture interrupted",
            ));
        }
        Ok(())
    }
}

fn column(name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_owned(),
        ordinal: 0,
        column_type: ColumnType::Integer {
            bits: 32,
            unsigned: false,
        },
        nullable: false,
        original_type_name: None,
        default_value: ColumnDefault::Unspecified,
        character_set: None,
        collation: None,
    }
}

#[async_trait]
impl DriverSession for FixtureSession {
    fn session_id(&self) -> SessionId {
        self.id
    }

    async fn use_catalog(&self, name: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("database:{name}"));
        if name == "missing" {
            return Err(Error::not_found(
                ErrorCode::METADATA_OBJECT_NOT_FOUND,
                "Unknown fixture database",
            ));
        }
        Ok(())
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        let proof = request.sql.contains("AS [sqarvo_readonly_proof]");
        let (name, value) = if proof {
            self.calls.lock().unwrap().push("proof".to_owned());
            let value = self.proof.load(Ordering::Relaxed);
            if value == -1 {
                self.pending_proof.notify_one();
                std::future::pending::<()>().await;
            }
            ("sqarvo_readonly_proof", value)
        } else {
            self.calls.lock().unwrap().push(request.sql);
            if self.native.execute.armed.swap(false, Ordering::Relaxed) {
                self.native.execute.wait().await;
            }
            if self.native.stale_query.swap(false, Ordering::Relaxed) {
                return Err(Error::not_found(
                    ErrorCode::SESSION_NOT_FOUND,
                    "Fixture session no longer exists",
                ));
            }
            ("value", 7)
        };
        let has_more = !proof && self.native.stream_query.swap(false, Ordering::Relaxed);
        Ok(ExecutionStart::single(
            StatementSummary {
                index: 0,
                sql_preview: String::new(),
                columns: vec![column(name)],
                rows_affected: None,
                has_result_set: true,
                elapsed: None,
            },
            Some(ResultBatch {
                statement_index: 0,
                rows: vec![vec![Cell::new(Value::Int(value))]],
                next_cursor: has_more.then(|| "fixture-cursor".into()),
                has_more,
            }),
        ))
    }

    async fn fetch(&self, id: &QueryId, _: u32, _: Option<&str>, _: u32) -> Result<ResultBatch> {
        *self.native.fetching.lock().unwrap() = Some(*id);
        self.native.fetch_entered.notify_one();
        std::future::pending().await
    }
    async fn cancel(&self, id: &QueryId) -> Result<()> {
        {
            let mut fetching = self.native.fetching.lock().unwrap();
            if *fetching == Some(*id) {
                fetching.take();
                // The fetch receipt was dropped. Only the physical driver has
                // observed retirement after an unacknowledged interrupt.
                self.retiring.store(true, Ordering::Release);
            }
        }
        let mut active = self.metadata.active.lock().unwrap();
        if active.as_ref().is_some_and(|(active, _)| active == id)
            && let Some((_, send)) = active.take()
        {
            let _ = send.send(());
        }
        Ok(())
    }
    async fn close(&self) -> Result<()> {
        if self.native.close.armed.swap(false, Ordering::Relaxed) {
            self.native.close.wait().await;
        }
        Ok(())
    }

    fn is_retiring(&self) -> bool {
        self.retiring.load(Ordering::Acquire)
    }
    fn metadata(&self) -> Option<&dyn MetadataProvider> {
        Some(self)
    }
}

#[async_trait]
impl MetadataProvider for FixtureSession {
    async fn list_children(
        &self,
        parent: Option<ObjectRef>,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list_children_filtered(parent, &ObjectFilter::none(), page)
            .await
    }

    async fn list_children_filtered(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        let (catalog, schema, kind, names): (_, _, _, &[&str]) = match parent.as_ref() {
            None => (None, None, ObjectKind::Catalog, &["archive", "primary"]),
            Some(ObjectRef {
                kind: ObjectKind::Catalog,
                qualified_name,
                ..
            }) if matches!(qualified_name.name.as_str(), "primary" | "archive")
                && qualified_name.catalog.as_deref() == Some(qualified_name.name.as_str())
                && qualified_name.schema.is_none() =>
            {
                (
                    qualified_name.catalog.clone(),
                    None,
                    ObjectKind::Schema,
                    &["human", "machine"],
                )
            }
            Some(ObjectRef {
                kind: ObjectKind::Schema,
                qualified_name,
                ..
            }) if qualified_name.catalog.is_some() && qualified_name.schema.is_none() => (
                qualified_name.catalog.clone(),
                Some(qualified_name.name.clone()),
                ObjectKind::Table,
                &["orders", "receipts"],
            ),
            _ => return Err(Error::internal("wrong metadata scope")),
        };
        let mut items: Vec<_> = names
            .iter()
            .filter(|name| {
                filter
                    .name
                    .as_ref()
                    .is_none_or(|filter| filter.value() == **name)
                    && (filter.kinds.is_empty() || filter.kinds.contains(&kind))
                    && page
                        .page_token
                        .as_ref()
                        .is_none_or(|after| **name > after.as_str())
            })
            .map(|name| ObjectNode {
                qualified_name: QualifiedName::new(catalog.clone(), schema.clone(), *name),
                kind: kind.clone(),
                display_name: (*name).to_owned(),
                has_children: false,
                comment: None,
                list_metadata: None,
            })
            .collect();
        let limit = page.effective_page_size() as usize;
        let more = items.len() > limit;
        items.truncate(limit);
        Ok(Page {
            next_page_token: items
                .last()
                .filter(|_| more)
                .map(|item| item.display_name.clone()),
            items,
            truncated: false,
        })
    }

    async fn list_children_for_read(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
        read: &MetadataRead,
    ) -> Result<Page<ObjectNode>> {
        self.metadata.read(MetadataStage::Child, read).await?;
        self.list_children_filtered(parent, filter, page).await
    }

    async fn columns(&self, _: &ObjectRef) -> Result<Vec<ColumnMeta>> {
        Err(Error::internal("use the metadata read interface"))
    }

    async fn describe_columns(
        &self,
        object: &ObjectRef,
        _: &MetadataRead,
    ) -> Result<Vec<DescribedColumn>> {
        let QualifiedName {
            catalog: Some(catalog),
            schema: Some(schema),
            ..
        } = &object.qualified_name
        else {
            return Err(Error::internal("missing SQL Server object identity"));
        };
        Ok(vec![DescribedColumn {
            column: column(&format!("{catalog}_{schema}")),
            identity: None,
            comment: None,
            generated: None,
            generation_expression: None,
        }])
    }

    async fn ddl(&self, _: &ObjectRef) -> Result<sqarvo_driver_api::Ddl> {
        Err(Error::internal("DDL is outside this fixture"))
    }

    async fn ddl_for_read(
        &self,
        _: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<sqarvo_driver_api::Ddl> {
        self.metadata.read(MetadataStage::Definition, read).await?;
        Ok(sqarvo_driver_api::Ddl::from_database(
            "CREATE VIEW fixture AS SELECT 1 AS id",
            "fixture",
        ))
    }

    async fn primary_key(&self, _: &ObjectRef) -> Result<PrimaryKey> {
        Ok(PrimaryKey {
            columns: Vec::new(),
        })
    }
}

fn fixture() -> (
    profile_access::TestAccess,
    Arc<FixtureSession>,
    ConnectionProfile,
) {
    fixture_with_config(r#"{"query_limits":{"timeout_ms":500,"max_rows":1,"max_concurrency":2}}"#)
}

fn fixture_with_config(
    config: &str,
) -> (
    profile_access::TestAccess,
    Arc<FixtureSession>,
    ConnectionProfile,
) {
    let session = Arc::new(FixtureSession {
        id: SessionId::new(),
        proof: Arc::new(AtomicI64::new(0)),
        calls: Arc::default(),
        pending_proof: Arc::default(),
        metadata: Arc::default(),
        native: Arc::default(),
        retiring: Arc::default(),
    });
    let mut registry = DriverRegistry::new();
    let driver_id = DriverId::new("sqlserver").unwrap();
    registry
        .register(Arc::new(FixtureDriver {
            session: session.clone(),
            descriptor: DriverDescriptor {
                id: driver_id.clone(),
                display_name: "Synthetic SQL Server".into(),
                version: "fixture".into(),
                supported_databases: Vec::new(),
                capabilities: Capabilities {
                    session_context: true,
                    session_catalog_switch: true,
                    ..Capabilities::default()
                },
            },
        }))
        .unwrap();
    let access = profile_access::service(
        sqarvo_mcp::config::parse(config)
            .unwrap()
            .validate()
            .unwrap(),
        Arc::new(SessionManager::new(Arc::new(registry))),
    );
    let profile = access
        .store
        .save(
            ConnectionProfile {
                profile_id: uuid::Uuid::nil(),
                revision: 0,
                name: "fixture".to_owned(),
                display_name: None,
                params: ConnectionParams {
                    driver_id,
                    host: "127.0.0.1".to_owned(),
                    port: 1,
                    database: Some("primary".into()),
                    username: None,
                    credential_ref: None,
                    tls: TlsMode::Disabled,
                    tls_server_name: None,
                    properties: BTreeMap::new(),
                },
                file_path: String::new(),
                last_used: None,
            },
            None,
        )
        .unwrap();
    (access, session, profile)
}

#[tokio::test]
async fn sqlserver_authorizes_shared_profiles_and_keeps_write_tools_closed() {
    let (access, session, profile) = fixture();
    access
        .store
        .set_mcp_access(McpAccessPolicy {
            enabled: true,
            read_only: false,
        })
        .unwrap();
    let id = profile.profile_id.to_string();
    let guard = access.guard();
    for operation in [
        OperationType::Insert,
        OperationType::Update,
        OperationType::Delete,
        OperationType::Ddl,
    ] {
        let error = guard
            .authorize_request(operation, Some(id.clone()))
            .await
            .err()
            .unwrap();
        assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
    }
    let error = explain::explain_query(
        &access,
        &explain::ExplainQueryParams {
            connection_alias: id,
            database: String::new(),
            sql: "SELECT 1".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
    assert_eq!(access.session_manager().active_count().await, 0);
    assert!(session.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sqlserver_dispatches_only_after_the_selected_database_proves_readonly() {
    let (access, session, profile) = fixture();
    let mut params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "missing".into(),
        sql: "SELECT TOP (1) id FROM [machine].[orders]".into(),
    };
    let error = query::execute_readonly_query(&access, &params)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::METADATA_OBJECT_NOT_FOUND);
    assert_eq!(&*session.calls.lock().unwrap(), &["database:missing"]);

    params.database = "archive".into();
    for deny in [1, 2, 3, 4] {
        session.calls.lock().unwrap().clear();
        session.proof.store(deny, Ordering::Relaxed);
        let error = query::execute_readonly_query(&access, &params)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::MCP_READONLY_VIOLATION);
        assert_eq!(
            &*session.calls.lock().unwrap(),
            &["database:archive", "proof"]
        );
    }

    session.calls.lock().unwrap().clear();
    params.database.clear();
    session.proof.store(0, Ordering::Relaxed);
    let answer = query::execute_readonly_query(&access, &params)
        .await
        .unwrap();
    assert_eq!(answer.output.rows, [[serde_json::json!(7)]]);
    assert_eq!(
        &*session.calls.lock().unwrap(),
        &["database:primary", "proof", params.sql.as_str()]
    );
}

#[tokio::test]
async fn sqlserver_cancels_during_proof_without_dispatching_user_sql() {
    let (access, session, profile) = fixture();
    session.proof.store(-1, Ordering::Relaxed);
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "archive".into(),
        sql: "SELECT 1".into(),
    };
    let cancellation = CancellationToken::new();
    let cancel = || cancellation.cancelled();
    let execution = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
    tokio::pin!(execution);
    tokio::select! {
        result = &mut execution => panic!("proof should be pending: {result:?}"),
        () = session.pending_proof.notified() => {}
    }
    let old = access.session_manager().list().await[0].connection_id;
    cancellation.cancel();
    assert_eq!(
        execution.await.unwrap_err().code(),
        ErrorCode::QUERY_CANCELLED
    );
    assert_eq!(
        &*session.calls.lock().unwrap(),
        &["database:archive", "proof"]
    );

    session.proof.store(0, Ordering::Relaxed);
    let result = query::execute_readonly_query(&access, &params)
        .await
        .unwrap();
    assert_eq!(result.output.row_count, 1);
    // list() and active_count() hide disconnecting entries. Disconnect by the
    // retired connection ID must report that its manager entry is gone.
    assert_eq!(
        access
            .session_manager()
            .disconnect(&old)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SESSION_NOT_FOUND
    );
    assert_eq!(access.session_manager().active_count().await, 1);
    assert_eq!(access.queries().active(), 0);
}

#[tokio::test]
async fn sqlserver_database_and_schema_discovery_resume_with_scope_bound_tokens() {
    let (access, _, profile) = fixture();
    let alias = profile.profile_id.to_string();
    let mut database_request = schema::ListDatabasesParams {
        connection_alias: alias.clone(),
        page_size: 1,
        page_token: None,
    };
    let databases = schema::list_databases(&access, &database_request)
        .await
        .unwrap();
    assert_eq!(databases.databases[0].name, "archive");
    assert!(databases.truncated);
    database_request.page_token = databases.next_page_token;
    let next = schema::list_databases(&access, &database_request)
        .await
        .unwrap();
    assert_eq!(next.databases[0].name, "primary");
    assert!(!next.truncated);

    let mut discovery = schema::DatabaseSchemaParams {
        connection_alias: alias.clone(),
        database: "archive".into(),
        page_size: 1,
        ..schema::DatabaseSchemaParams::default()
    };
    let first = schema::get_database_schema(&access, &discovery)
        .await
        .unwrap();
    assert_eq!(first.objects[0].kind, "schema");
    assert_eq!(first.objects[0].name, "human");
    let resource =
        sqarvo_mcp::resources::read(&access, &format!("database://{alias}/archive/schema"))
            .await
            .unwrap();
    let resource_json: serde_json::Value = serde_json::from_str(&resource.json).unwrap();
    assert_eq!(resource_json["objects"][0]["name"], "human");
    assert!(
        resource_json["guidance"]
            .as_str()
            .unwrap()
            .contains("get_database_schema")
    );
    discovery.page_token = resource_json["next_page_token"].as_str().map(str::to_owned);
    assert_eq!(discovery.page_token, first.next_page_token);
    let next = schema::get_database_schema(&access, &discovery)
        .await
        .unwrap();
    assert_eq!(next.objects[0].name, "machine");
    assert!(!next.truncated);
    discovery.database = "primary".into();
    let error = schema::get_database_schema(&access, &discovery)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::MCP_INVALID_ARGUMENT);
}

#[tokio::test]
async fn sqlserver_metadata_routes_same_name_by_database_and_schema() {
    let (access, _, profile) = fixture();
    let alias = profile.profile_id.to_string();
    let tables = schema::list_tables(
        &access,
        &schema::ListTablesParams {
            connection_alias: alias.clone(),
            database: "archive".into(),
            schema: "machine".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(tables.tables[0].name, "orders");
    let mut params = schema::DatabaseSchemaParams {
        connection_alias: alias.clone(),
        database: "archive".into(),
        schema: "machine".into(),
        tables: Vec::new(),
        include_columns: true,
        include_indexes: false,
        include_foreign_keys: false,
        page_size: 1,
        page_token: None,
    };
    let first = schema::get_database_schema(&access, &params).await.unwrap();
    assert_eq!(first.objects[0].name, "orders");
    params.page_token = first.next_page_token;
    let next = schema::get_database_schema(&access, &params).await.unwrap();
    assert_eq!(next.objects[0].name, "receipts");
    params.schema = "human".into();
    let error = schema::get_database_schema(&access, &params)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::MCP_INVALID_ARGUMENT);
    for (database, schema, column) in [
        ("primary", "human", "primary_human"),
        ("archive", "machine", "archive_machine"),
    ] {
        let response = sqarvo_mcp::resources::read(
            &access,
            &format!("database://{alias}/{database}/{schema}/tables/orders"),
        )
        .await
        .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&response.json).unwrap();
        assert_eq!(payload["columns"][0]["name"], column);
    }
    let legacy = sqarvo_mcp::resources::read(
        &access,
        &format!("database://{alias}/archive/tables/orders"),
    )
    .await
    .unwrap_err();
    assert_eq!(legacy.code(), ErrorCode::MCP_INVALID_ARGUMENT);
}

#[tokio::test]
async fn sqlserver_profile_waiters_keep_global_capacity_available_and_respect_the_deadline() {
    let (access, session, first) = fixture();
    let mut second = first.clone();
    second.profile_id = uuid::Uuid::nil();
    second.revision = 0;
    second.name = "other".into();
    second.params.database = Some("archive".into());
    let second = access.store.save(second, None).unwrap();

    let first_alias = first.profile_id.to_string();
    let holding = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let holder = tokio::spawn({
        let service = (*access).clone();
        let alias = first_alias.clone();
        let holding = Arc::clone(&holding);
        let release = Arc::clone(&release);
        async move {
            service
                .run(&alias, |_| async {
                    holding.notify_one();
                    release.notified().await;
                    Ok(())
                })
                .await
        }
    });
    holding.notified().await;

    let cancel = CancellationToken::new();
    let skipped = query::ExecuteReadonlyQueryParams {
        connection_alias: first_alias.clone(),
        database: "primary".into(),
        sql: "SELECT 9".into(),
    };
    let signal = || cancel.cancelled();
    let queued = query::execute_readonly_query_with_cancel(&access, &skipped, &signal);
    tokio::pin!(queued);
    assert!(
        tokio::time::timeout(Duration::from_millis(35), &mut queued)
            .await
            .is_err()
    );

    let sample = query::GetTableSampleParams {
        connection_alias: second.profile_id.to_string(),
        database: "archive".into(),
        schema: "machine".into(),
        table: "orders".into(),
        limit: 1,
    };
    let rows = query::get_table_sample(&access, &sample).await.unwrap();
    assert_eq!(rows.rows, [[serde_json::json!(7)]]);
    cancel.cancel();
    assert_eq!(queued.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);

    let timed_out = query::GetTableSampleParams {
        connection_alias: first_alias,
        ..sample
    };
    let error = query::get_table_sample(&access, &timed_out)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::MCP_QUERY_TIMEOUT);
    assert_eq!(
        &*session.calls.lock().unwrap(),
        &[
            "database:archive",
            "proof",
            "SELECT * FROM [machine].[orders]"
        ]
    );
    release.notify_one();
    holder.await.unwrap().unwrap();

    session.proof.store(1, Ordering::Relaxed);
    let error = query::get_table_sample(&access, &timed_out)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::MCP_READONLY_VIOLATION);
    assert_eq!(
        session
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.starts_with("SELECT"))
            .count(),
        1
    );
}

#[tokio::test]
async fn sqlserver_cancels_metadata_lookup_and_definition_using_the_active_operation_id() {
    let (access, session, profile) = fixture();
    for stage in [MetadataStage::Child, MetadataStage::Definition] {
        *session.metadata.block.lock().unwrap() = Some(stage);
        session.metadata.trace.lock().unwrap().clear();

        let alias = profile.profile_id.to_string();
        let service = (*access).clone();
        let worker = tokio::spawn(async move {
            schema::get_table_ddl(
                &service,
                &schema::DescribeTableParams {
                    connection_alias: alias,
                    database: "archive".into(),
                    schema: "machine".into(),
                    table: "orders".into(),
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), session.metadata.entered.notified())
            .await
            .unwrap();
        let id = session.metadata.active.lock().unwrap().as_ref().unwrap().0;
        assert!(
            session
                .metadata
                .trace
                .lock()
                .unwrap()
                .iter()
                .all(|(_, observed)| *observed == id)
        );

        worker.abort();
        let _ = worker.await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while access.queries().active() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the native operation must acknowledge the request's exact query ID");
        assert!(session.metadata.active.lock().unwrap().is_none());
    }
}

#[tokio::test]
async fn sqlserver_sample_deadline_in_global_queue_does_not_open_a_connection() {
    let (access, session, profile) = fixture();
    let _first = access.acquire_permit().await.unwrap();
    let _second = access.acquire_permit().await.unwrap();
    let sample = query::GetTableSampleParams {
        connection_alias: profile.profile_id.to_string(),
        database: "archive".into(),
        schema: "machine".into(),
        table: "orders".into(),
        limit: 1,
    };
    let error = query::get_table_sample(&access, &sample).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::MCP_QUERY_TIMEOUT);
    assert_eq!(access.session_manager().active_count().await, 0);
    assert!(session.calls.lock().unwrap().is_empty());
}

async fn wait_for_gate(entered: &Notify) {
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("fixture never entered the native operation");
}

async fn assert_one_read_permit_in_use(access: &sqarvo_mcp::access::AccessService) {
    let _spare = tokio::time::timeout(Duration::from_secs(1), access.acquire_permit())
        .await
        .expect("a second profile should have one spare permit")
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), access.acquire_permit())
            .await
            .is_err(),
        "the native owner released its admission too early"
    );
}

async fn wait_for_read_cleanup(access: &sqarvo_mcp::access::AccessService) {
    tokio::time::timeout(Duration::from_secs(2), async {
        let _one = access.acquire_permit().await.unwrap();
        let _two = access.acquire_permit().await.unwrap();
    })
    .await
    .expect("cleanup did not return admission");
}

async fn assert_late_login_is_closed(
    access: &sqarvo_mcp::access::AccessService,
    session: &FixtureSession,
    params: &query::ExecuteReadonlyQueryParams,
) {
    assert_one_read_permit_in_use(access).await;
    // A second request on the same profile must wait even with a global permit free.
    assert!(
        tokio::time::timeout(
            Duration::from_millis(30),
            query::execute_readonly_query(access, params)
        )
        .await
        .is_err()
    );
    session.native.close.armed.store(true, Ordering::Relaxed);
    session.native.login.proceed.notify_one();
    wait_for_gate(&session.native.close.entered).await;
    assert_one_read_permit_in_use(access).await;
    session.native.close.proceed.notify_one();
    wait_for_read_cleanup(access).await;
    assert_eq!(access.session_manager().active_count().await, 0);
}

#[tokio::test]
async fn sqlserver_cancel_keeps_admission_during_initial_login_and_reconnect() {
    for retry in [false, true] {
        let (access, session, profile) = fixture();
        let params = query::ExecuteReadonlyQueryParams {
            connection_alias: profile.profile_id.to_string(),
            database: "primary".into(),
            sql: "SELECT 1".into(),
        };
        if retry {
            query::execute_readonly_query(&access, &params)
                .await
                .unwrap();
            session.native.stale_query.store(true, Ordering::Relaxed);
            session.calls.lock().unwrap().clear();
        }
        session.native.login.armed.store(true, Ordering::Relaxed);
        let cancellation = CancellationToken::new();
        let cancel = || cancellation.cancelled();
        let query = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
        tokio::pin!(query);
        tokio::select! {
            result = &mut query => panic!("login returned before cancellation: {result:?}"),
            () = wait_for_gate(&session.native.login.entered) => {}
        }
        cancellation.cancel();
        assert_eq!(query.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
        assert_late_login_is_closed(&access, &session, &params).await;
        assert_eq!(
            session.calls.lock().unwrap().as_slice(),
            if retry {
                &["database:primary", "proof", "SELECT 1"][..]
            } else {
                &[]
            }
        );
        query::execute_readonly_query(&access, &params)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn sqlserver_shutdown_waits_for_cancelled_login_and_native_close() {
    let (access, session, profile) = fixture();
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "primary".into(),
        sql: "SELECT 1".into(),
    };
    session.native.login.armed.store(true, Ordering::Relaxed);
    session.native.close.armed.store(true, Ordering::Relaxed);
    let cancellation = CancellationToken::new();
    let cancel = || cancellation.cancelled();
    let query = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
    tokio::pin!(query);
    tokio::select! {
        result = &mut query => panic!("login settled before cancellation: {result:?}"),
        () = wait_for_gate(&session.native.login.entered) => {}
    }
    cancellation.cancel();
    assert_eq!(query.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    let shutdown = access.close_all();
    tokio::pin!(shutdown);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut shutdown)
            .await
            .is_err()
    );
    session.native.login.proceed.notify_one();
    tokio::select! {
        () = &mut shutdown => panic!("shutdown finished before native close started"),
        () = wait_for_gate(&session.native.close.entered) => {}
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut shutdown)
            .await
            .is_err()
    );
    session.native.close.proceed.notify_one();
    tokio::time::timeout(Duration::from_secs(2), shutdown)
        .await
        .unwrap();
    assert_eq!(access.session_manager().active_count().await, 0);
    assert!(session.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sqlserver_revocation_during_login_holds_admission_until_native_close() {
    let (access, session, profile) = fixture();
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "primary".into(),
        sql: "SELECT 1".into(),
    };
    session.native.login.armed.store(true, Ordering::Relaxed);
    session.native.close.armed.store(true, Ordering::Relaxed);
    let cancellation = CancellationToken::new();
    let cancel = || cancellation.cancelled();
    let query = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
    tokio::pin!(query);
    tokio::select! {
        result = &mut query => panic!("login settled before revocation: {result:?}"),
        () = wait_for_gate(&session.native.login.entered) => {}
    }
    access
        .store
        .set_mcp_access(McpAccessPolicy {
            enabled: false,
            read_only: true,
        })
        .unwrap();
    session.native.login.proceed.notify_one();
    tokio::select! {
        result = &mut query => panic!("request settled before native close: {result:?}"),
        () = wait_for_gate(&session.native.close.entered) => {}
    }
    cancellation.cancel();
    assert_eq!(query.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    assert_one_read_permit_in_use(&access).await;
    assert!(session.calls.lock().unwrap().is_empty());
    session.native.close.proceed.notify_one();
    wait_for_read_cleanup(&access).await;
    assert_eq!(access.session_manager().active_count().await, 0);
}

#[tokio::test]
async fn sqlserver_revocation_after_dispatch_holds_admission_until_native_close() {
    let (access, session, profile) = fixture();
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "primary".into(),
        sql: "SELECT 1".into(),
    };
    session.native.execute.armed.store(true, Ordering::Relaxed);
    session.native.close.armed.store(true, Ordering::Relaxed);
    let cancellation = CancellationToken::new();
    let cancel = || cancellation.cancelled();
    let query = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
    tokio::pin!(query);
    tokio::select! {
        result = &mut query => panic!("query settled before native execution: {result:?}"),
        () = wait_for_gate(&session.native.execute.entered) => {}
    }
    let connection = access.session_manager().list().await[0].connection_id;
    access
        .store
        .set_mcp_access(McpAccessPolicy::default())
        .unwrap();
    assert_eq!(
        access.statuses().await.unwrap_err().code(),
        ErrorCode::MCP_CONNECTION_DENIED
    );
    cancellation.cancel();
    assert_eq!(query.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    session.native.execute.proceed.notify_one();
    wait_for_gate(&session.native.close.entered).await;
    assert_one_read_permit_in_use(&access).await;
    session.native.close.proceed.notify_one();
    wait_for_read_cleanup(&access).await;
    assert_eq!(
        access
            .session_manager()
            .disconnect(&connection)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SESSION_NOT_FOUND
    );
}

#[tokio::test]
async fn sqlserver_metadata_revocation_after_dispatch_holds_admission_until_native_close() {
    let (access, session, profile) = fixture();
    *session.metadata.block.lock().unwrap() = Some(MetadataStage::Definition);
    session.native.close.armed.store(true, Ordering::Relaxed);
    let service = (*access).clone();
    let request = tokio::spawn(async move {
        schema::get_table_ddl(
            &service,
            &schema::DescribeTableParams {
                connection_alias: profile.profile_id.to_string(),
                database: "archive".into(),
                schema: "machine".into(),
                table: "orders".into(),
            },
        )
        .await
    });
    wait_for_gate(&session.metadata.entered).await;
    let connection = access.session_manager().list().await[0].connection_id;
    let operation = session.metadata.active.lock().unwrap().as_ref().unwrap().0;
    access
        .store
        .set_mcp_access(McpAccessPolicy::default())
        .unwrap();
    assert_eq!(
        access.statuses().await.unwrap_err().code(),
        ErrorCode::MCP_CONNECTION_DENIED
    );
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());

    wait_for_gate(&session.native.close.entered).await;
    assert!(session.metadata.active.lock().unwrap().is_none());
    assert!(
        session
            .metadata
            .trace
            .lock()
            .unwrap()
            .contains(&(MetadataStage::Definition, operation))
    );
    assert_one_read_permit_in_use(&access).await;
    session.native.close.proceed.notify_one();
    wait_for_read_cleanup(&access).await;
    assert_eq!(access.queries().active(), 0);
    assert_eq!(
        access
            .session_manager()
            .disconnect(&connection)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SESSION_NOT_FOUND
    );
}

#[tokio::test]
async fn sqlserver_metadata_timeout_keeps_admission_during_login() {
    let (access, session, profile) = fixture_with_config(
        r#"{"query_limits":{"timeout_ms":100,"max_rows":1,"max_concurrency":2}}"#,
    );
    let alias = profile.profile_id.to_string();
    session.native.login.armed.store(true, Ordering::Relaxed);
    let params = schema::ListDatabasesParams {
        connection_alias: alias.clone(),
        ..schema::ListDatabasesParams::default()
    };
    let read = schema::list_databases(&access, &params);
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => panic!("login returned before timeout: {result:?}"),
        () = wait_for_gate(&session.native.login.entered) => {}
    }
    assert_eq!(read.await.unwrap_err().code(), ErrorCode::MCP_QUERY_TIMEOUT);
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: alias,
        database: "primary".into(),
        sql: "SELECT 1".into(),
    };
    assert_late_login_is_closed(&access, &session, &params).await;
    assert!(session.metadata.trace.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sqlserver_fetch_retirement_disconnects_without_another_tool_call() {
    let (access, session, profile) = fixture_with_config(
        r#"{"query_limits":{"timeout_ms":500,"max_rows":2,"max_concurrency":2}}"#,
    );
    session.native.stream_query.store(true, Ordering::Relaxed);
    session.native.close.armed.store(true, Ordering::Relaxed);
    let token = CancellationToken::new();
    let cancel = || token.cancelled();
    let params = query::ExecuteReadonlyQueryParams {
        connection_alias: profile.profile_id.to_string(),
        database: "primary".into(),
        sql: "SELECT 1".into(),
    };
    let query = query::execute_readonly_query_with_cancel(&access, &params, &cancel);
    tokio::pin!(query);
    tokio::select! {
        result = &mut query => panic!("query returned before the fetch was canceled: {result:?}"),
        () = wait_for_gate(&session.native.fetch_entered) => {}
    }
    let old = access.session_manager().list().await[0].connection_id;
    token.cancel();
    assert_eq!(query.await.unwrap_err().code(), ErrorCode::QUERY_CANCELLED);
    wait_for_gate(&session.native.close.entered).await;
    assert_one_read_permit_in_use(&access).await;
    session.native.close.proceed.notify_one();
    wait_for_read_cleanup(&access).await;
    assert_eq!(
        access
            .session_manager()
            .disconnect(&old)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::SESSION_NOT_FOUND
    );
    assert_eq!(access.queries().active(), 0);
}

#[tokio::test]
async fn sqlserver_schema_resource_omits_continuation_when_schema_tool_is_disabled() {
    let (access, _, profile) =
        fixture_with_config(r#"{"enabled_tools":[],"query_limits":{"max_rows":1}}"#);
    let resource = sqarvo_mcp::resources::read(
        &access,
        &format!("database://{}/archive/schema", profile.profile_id),
    )
    .await
    .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&resource.json).unwrap();
    assert_eq!(payload["objects"][0]["name"], "human");
    assert_eq!(payload["truncated"], true);
    assert!(payload.get("next_page_token").is_none());
    assert!(payload["guidance"].as_str().unwrap().contains("disabled"));
}
