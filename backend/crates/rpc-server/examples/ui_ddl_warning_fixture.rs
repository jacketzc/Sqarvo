//! Test companion for the isolated Linux DDL warning probe.
//!
//! Use real authenticated services backed by the probe's SQLite file. Only the
//! successful `GetDdl` response for the probe's lossy table is replaced.

#[cfg(target_os = "linux")]
mod linux {
    use std::env;
    use std::io;
    use std::path::PathBuf;
    use std::sync::Arc;

    use sqarvo_connection::SessionManager;
    use sqarvo_drivers::DriverRegistry;
    use sqarvo_local_store::endpoint::EndpointPublication;
    use sqarvo_local_store::{
        AppPaths, AuthToken, CredentialStore, EndpointInfo, MemoryCredentialStore, ProfileStore,
    };
    use sqarvo_query_engine::{QueryLimits, QueryRegistry};
    use sqarvo_rpc_server::auth::TokenInterceptor;
    use sqarvo_rpc_server::proto::services::v1::{
        DdlSource, GetColumnsRequest, GetColumnsResponse, GetDdlRequest, GetDdlResponse,
        GetPrimaryKeyRequest, GetPrimaryKeyResponse, ListNodesRequest, ListNodesResponse,
        ObjectKind,
        connection_profile_service_server::ConnectionProfileServiceServer,
        connection_service_server::ConnectionServiceServer,
        credential_service_server::CredentialServiceServer,
        metadata_service_server::{MetadataService, MetadataServiceServer},
        query_service_server::QueryServiceServer,
        schema_service_server::SchemaServiceServer,
        system_service_server::SystemServiceServer,
        table_data_service_server::TableDataServiceServer,
        transaction_service_server::TransactionServiceServer,
    };
    use sqarvo_rpc_server::services::MetadataServiceImpl;
    use sqarvo_rpc_server::{LocalListener, PROTOCOL_VERSION, Services};
    use time::OffsetDateTime;
    use tokio::signal::unix::{SignalKind, signal};
    use tokio_stream::wrappers::UnixListenerStream;
    use tonic::transport::Server;
    use tonic::{Request, Response, Status};

    struct DdlWarningMetadata(MetadataServiceImpl);

    #[tonic::async_trait]
    impl MetadataService for DdlWarningMetadata {
        async fn list_nodes(
            &self,
            request: Request<ListNodesRequest>,
        ) -> Result<Response<ListNodesResponse>, Status> {
            self.0.list_nodes(request).await
        }

        async fn get_columns(
            &self,
            request: Request<GetColumnsRequest>,
        ) -> Result<Response<GetColumnsResponse>, Status> {
            self.0.get_columns(request).await
        }

        async fn get_primary_key(
            &self,
            request: Request<GetPrimaryKeyRequest>,
        ) -> Result<Response<GetPrimaryKeyResponse>, Status> {
            self.0.get_primary_key(request).await
        }

        async fn get_ddl(
            &self,
            request: Request<GetDdlRequest>,
        ) -> Result<Response<GetDdlResponse>, Status> {
            let lossy_table = request.get_ref().object.as_ref().is_some_and(|object| {
                object.kind == ObjectKind::Table as i32 && object.name == "ddl_lossy"
            });
            let mut response = self.0.get_ddl(request).await?;
            if lossy_table {
                *response.get_mut() = GetDdlResponse {
                    ddl: "CREATE TABLE ddl_lossy(id INTEGER PRIMARY KEY)".into(),
                    exact: false,
                    source: DdlSource::Synthesized as i32,
                    source_detail: "由合成表元数据拼装；不含 CHECK 约束".into(),
                    generator_version: "ui-fixture/1".into(),
                };
            }
            Ok(response)
        }
    }

    #[tokio::main(flavor = "current_thread")]
    pub(super) async fn run() -> Result<(), Box<dyn std::error::Error>> {
        let run = PathBuf::from(env::var_os("SQARVO_UI_RUN_DIR").ok_or(isolation_error())?);
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or(isolation_error())?);
        let home = env::current_dir()?;
        if runtime.parent() != Some(run.as_path()) || home.parent() != Some(&run.join("work")) {
            return Err(isolation_error().into());
        }

        let paths = AppPaths::from_roots(
            home.join("config"),
            home.join("data"),
            runtime.join("sqarvo"),
        );
        let mut publication = EndpointPublication::acquire(&paths.endpoint_file())?;
        if publication.previous()?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Fixture endpoint already exists",
            )
            .into());
        }
        let socket_path = paths.socket_path();
        let LocalListener::Unix { listener, socket } = LocalListener::bind_unix(&socket_path)?
        else {
            return Err(io::Error::other("Expected a private Unix socket").into());
        };
        let token = AuthToken::generate();
        let mut terminate = signal(SignalKind::terminate())?;
        let registry = Arc::new(DriverRegistry::with_builtin_drivers());
        let credentials: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let sessions = Arc::new(SessionManager::with_credential_store(
            Arc::clone(&registry),
            Arc::clone(&credentials),
        ));
        let services = Services::new(
            sessions,
            registry,
            Arc::new(QueryRegistry::new(QueryLimits::default())),
            credentials,
        )
        .with_profile_store(ProfileStore::new(&paths))
        .with_schema_storage(&paths);

        publication.publish(&EndpointInfo {
            transport: sqarvo_local_store::TransportKind::Unix,
            socket_path: Some(socket_path.to_string_lossy().into_owned()),
            host: None,
            port: None,
            token: token.expose().to_owned(),
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION.into(),
            service_version: env!("CARGO_PKG_VERSION").into(),
            created_at: OffsetDateTime::now_utc(),
        })?;
        let auth = TokenInterceptor::new(token);
        Server::builder()
            .add_service(SystemServiceServer::with_interceptor(
                services.system,
                auth.clone(),
            ))
            .add_service(ConnectionServiceServer::with_interceptor(
                services.connection,
                auth.clone(),
            ))
            .add_service(CredentialServiceServer::with_interceptor(
                services.credential,
                auth.clone(),
            ))
            .add_service(ConnectionProfileServiceServer::with_interceptor(
                services.profile,
                auth.clone(),
            ))
            .add_service(MetadataServiceServer::with_interceptor(
                DdlWarningMetadata(services.metadata),
                auth.clone(),
            ))
            .add_service(SchemaServiceServer::with_interceptor(
                services.schema,
                auth.clone(),
            ))
            .add_service(QueryServiceServer::with_interceptor(
                services.query,
                auth.clone(),
            ))
            .add_service(TransactionServiceServer::with_interceptor(
                services.transaction,
                auth.clone(),
            ))
            .add_service(TableDataServiceServer::with_interceptor(
                services.table_data,
                auth,
            ))
            .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async move {
                terminate.recv().await;
                // This fixture never starts MCP. Acknowledge the launcher's shutdown protocol.
                println!("mcp reaped");
            })
            .await?;
        drop(socket);
        Ok(())
    }

    fn isolation_error() -> io::Error {
        io::Error::other("Start the DDL warning fixture through the isolated UI runner")
    }
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {}
