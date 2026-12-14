use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, RootCertStore};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{
    Capabilities, ConnectionParams, ConnectionTestReport, DatabaseFlavor, Driver, DriverDescriptor,
    DriverId, DriverSession, Secret, TlsMode,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_postgres::{CancelToken, Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;
use tracing::instrument::WithSubscriber;

use crate::error::{deadline, postgres, unsupported};
use crate::session::Session;
use crate::wire::Wire;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// PostgreSQL driver. Each connection is bound to one native database.
pub struct PostgresqlDriver {
    descriptor: DriverDescriptor,
}

impl PostgresqlDriver {
    /// Construct the PostgreSQL driver descriptor.
    pub fn new() -> Self {
        Self {
            descriptor: DriverDescriptor {
                id: DriverId::new("postgresql").expect("static PostgreSQL driver ID"),
                display_name: "PostgreSQL".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                supported_databases: vec![DatabaseFlavor {
                    name: "PostgreSQL".to_owned(),
                    min_version: None,
                    max_version: None,
                }],
                capabilities: Capabilities {
                    transactions: true,
                    query_cancellation: true,
                    streaming_results: true,
                    multiple_statements: true,
                    ddl_generation: true,
                    parameterized_statements: true,
                    catalogs: true,
                    server_side_pagination: true,
                    table_browse_sort_filter_total: true,
                    row_editing: true,
                    schemas: true,
                    session_context: true,
                    // Catalogs list routines and triggers. The SPI flags also require
                    // native definitions, which this driver only provides for relations.
                    ..Capabilities::default()
                },
            },
        }
    }

    async fn open(&self, params: &ConnectionParams, secret: Option<&Secret>) -> Result<Session> {
        params.validate()?;
        if params.driver_id != self.descriptor.id {
            return Err(invalid_config("Unexpected driver ID for PostgreSQL"));
        }
        let user = params
            .username
            .as_deref()
            .filter(|user| !user.is_empty())
            .ok_or_else(|| invalid_config("PostgreSQL requires a username"))?;
        if params.host.contains(['\0', ',']) || params.host.starts_with('/') {
            return Err(invalid_config(
                "PostgreSQL requires a single TCP hostname or address",
            ));
        }
        if user.contains('\0')
            || params
                .database
                .as_deref()
                .is_some_and(|db| db.is_empty() || db.contains('\0'))
        {
            return Err(invalid_config("Invalid PostgreSQL username or database"));
        }
        let mut config = Config::new();
        config.user(user);
        if let Some(database) = &params.database {
            config.dbname(database);
        }
        if let Some(secret) = secret {
            config.password(secret.expose());
        }
        let (tls, ssl_mode) = transport(params).await?;
        config.ssl_mode(ssl_mode);
        let endpoint = (
            &*params.host,
            if params.port == 0 { 5432 } else { params.port },
        );
        let Connected {
            client,
            connection,
            standard_strings,
            peer,
            frame_limit,
        } = timeout(CONNECT_TIMEOUT, quiet(tls.connect(&config, endpoint)))
            .await
            .map_err(|_| deadline())??;
        drop(config);

        // An aborted connection task closes the socket on every initialization failure.
        let mut owner = ConnectionOwner(Some(connection));
        let info = timeout(
            CONNECT_TIMEOUT,
            quiet(client.query_one(
                "SELECT pg_catalog.current_database()::pg_catalog.text,                         pg_catalog.current_setting('server_version')",
                &[],
            )),
        )
        .await
        .map_err(|_| deadline())?
        .map_err(|error| postgres(&error))?;
        let database = info.try_get(0).map_err(|error| postgres(&error))?;
        let version = info.try_get(1).map_err(|error| postgres(&error))?;
        let connection = owner
            .0
            .take()
            .ok_or_else(|| Error::internal("PostgreSQL connection ownership lost"))?;
        Ok(Session::new(
            client,
            connection,
            tls,
            database,
            version,
            standard_strings,
            peer,
            frame_limit,
        ))
    }
}

impl Default for PostgresqlDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Driver for PostgresqlDriver {
    fn catalog_requires_connection(&self) -> bool {
        true
    }

    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        Ok(Box::new(self.open(params, secret).await?))
    }

    async fn test_connection(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        let start = Instant::now();
        let session = self.open(params, secret).await?;
        let report = ConnectionTestReport {
            reachable: true,
            latency: start.elapsed(),
            server_version: Some(session.version.clone()),
            warnings: Vec::new(),
        };
        session.close().await?;
        Ok(report)
    }
}

struct ConnectionOwner(Option<tokio::task::JoinHandle<()>>);

impl Drop for ConnectionOwner {
    fn drop(&mut self) {
        if let Some(connection) = &self.0 {
            connection.abort();
        }
    }
}

fn invalid_config(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::CONFIG_INVALID, message)
}

async fn transport(params: &ConnectionParams) -> Result<(Transport, SslMode)> {
    Ok(match params.tls {
        TlsMode::Disabled
            if params.tls_server_name.is_none()
                && !params.properties.contains_key("tls_ca_pem") =>
        {
            (Transport::Plain, SslMode::Disable)
        }
        TlsMode::Disabled => {
            return Err(invalid_config("TLS verification settings require TLS"));
        }
        TlsMode::Unspecified | TlsMode::VerifyFull => {
            let name = params
                .tls_server_name
                .clone()
                .unwrap_or_else(|| params.host.clone());
            ServerName::try_from(name.as_str())
                .map_err(|_| invalid_config("Invalid PostgreSQL TLS server name"))?;
            let pem = params.properties.get("tls_ca_pem").cloned();
            let connector = tokio::task::spawn_blocking(move || verified_tls(name, pem.as_deref()))
                .await
                .map_err(|_| Error::internal("PostgreSQL TLS setup task failed"))??;
            (Transport::Verified(connector), SslMode::Require)
        }
        TlsMode::Preferred | TlsMode::Required | TlsMode::VerifyCa => {
            return Err(unsupported(
                "PostgreSQL supports TLS VerifyFull or explicitly disabled TLS",
            ));
        }
    })
}

fn verified_tls(name: String, pem: Option<&str>) -> Result<NamedTls> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = pem {
        if pem.len() > 128 * 1024 {
            return Err(invalid_config("PostgreSQL CA bundle is too large"));
        }
        for certificate in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            roots
                .add(certificate.map_err(|_| invalid_config("Invalid PostgreSQL CA bundle"))?)
                .map_err(|_| invalid_config("Invalid PostgreSQL CA certificate"))?;
        }
    } else {
        let certificates = rustls_native_certs::load_native_certs();
        roots.add_parsable_certificates(certificates.certs);
    }
    if roots.is_empty() {
        return Err(invalid_config(
            "No trusted PostgreSQL TLS certificates are available",
        ));
    }
    let config =
        ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::internal("Could not configure PostgreSQL TLS protocols"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(NamedTls {
        name,
        connector: MakeRustlsConnect::new(config),
    })
}

#[derive(Clone)]
pub(crate) struct NamedTls {
    name: String,
    connector: MakeRustlsConnect,
}

impl NamedTls {
    fn connector<S>(&self) -> <MakeRustlsConnect as MakeTlsConnect<S>>::TlsConnect
    where
        MakeRustlsConnect: MakeTlsConnect<S, Error = std::convert::Infallible>,
    {
        let mut connector = self.connector.clone();
        match connector.make_tls_connect(&self.name) {
            Ok(tls) => tls,
            Err(never) => match never {},
        }
    }
}

struct BoundedTls<T>(T, Arc<AtomicBool>);

impl<S, T> TlsConnect<S> for BoundedTls<T>
where
    S: Send + 'static,
    T: TlsConnect<S> + Send + 'static,
    T::Future: Send,
{
    type Stream = Wire<T::Stream>;
    type Error = T::Error;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let tls = self.0.connect(stream).await?;
            Ok(Wire::new(tls, Some(self.1)))
        })
    }
}

pub(crate) enum Transport {
    Plain,
    Verified(NamedTls),
}

struct Connected {
    client: Client,
    connection: tokio::task::JoinHandle<()>,
    standard_strings: Arc<AtomicBool>,
    peer: SocketAddr,
    frame_limit: Arc<AtomicBool>,
}

impl Transport {
    async fn connect(&self, config: &Config, endpoint: (&str, u16)) -> Result<Connected> {
        let socket = TcpStream::connect(endpoint)
            .await
            .map_err(|_| socket_error())?;
        socket.set_nodelay(true).map_err(|_| socket_error())?;
        let peer = socket.peer_addr().map_err(|_| socket_error())?;
        let limit = Arc::new(AtomicBool::new(false));
        let (client, connection, standard_strings) = match self {
            Self::Plain => {
                connect_with(config, Wire::new(socket, Some(limit.clone())), NoTls).await?
            }
            Self::Verified(tls) => {
                connect_with(
                    config,
                    Wire::new(socket, None),
                    BoundedTls(tls.connector::<Wire<TcpStream>>(), limit.clone()),
                )
                .await?
            }
        };
        Ok(Connected {
            client,
            connection,
            standard_strings,
            peer,
            frame_limit: limit,
        })
    }

    pub(crate) async fn cancel(&self, peer: SocketAddr, token: CancelToken) -> Result<()> {
        let socket = TcpStream::connect(peer).await.map_err(|_| socket_error())?;
        let socket = socket.into_std().map_err(|_| socket_error())?;
        // cancel_query_raw consumes its I/O object. Keep a descriptor to
        // observe the server closing the cancel socket.
        let mut receipt = TcpStream::from_std(socket.try_clone().map_err(|_| socket_error())?)
            .map_err(|_| socket_error())?;
        let sender = TcpStream::from_std(socket).map_err(|_| socket_error())?;
        match self {
            Self::Plain => token.cancel_query_raw(sender, NoTls).await,
            Self::Verified(tls) => {
                token
                    .cancel_query_raw(sender, CancelTls(tls.connector::<TcpStream>()))
                    .await
            }
        }
        .map_err(|error| postgres(&error))?;
        await_cancel_close(&mut receipt).await
    }
}

struct CancelTls<T>(T);

impl<S, T> TlsConnect<S> for CancelTls<T>
where
    S: Send + 'static,
    T: TlsConnect<S> + Send + 'static,
    T::Future: Send,
{
    type Stream = CancelStream<T::Stream>;
    type Error = T::Error;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move { self.0.connect(stream).await.map(CancelStream) })
    }
}

/// The server closes a `CancelRequest` connection without an application reply.
/// Sending TLS `close_notify` first can race that close and turn the observable
/// EOF into a reset if the server leaves the alert unread.
struct CancelStream<S>(S);

impl<S: AsyncRead + Unpin> AsyncRead for CancelStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for CancelStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // cancel_query_raw has already flushed the one encrypted request.
        // The receipt descriptor keeps the socket open until its peer closes.
        Poll::Ready(Ok(()))
    }
}

impl<S: TlsStream + Unpin> TlsStream for CancelStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        self.0.channel_binding()
    }
}

async fn await_cancel_close(socket: &mut TcpStream) -> Result<()> {
    // The cancel connection has no application reply. Bound trailing transport
    // data as well as time (the entire exchange runs under CLEANUP_TIMEOUT).
    let mut trailing = [0; 1024];
    let mut bytes = 0;
    loop {
        let read = socket
            .read(&mut trailing)
            .await
            .map_err(|_| socket_error())?;
        if read == 0 {
            return Ok(());
        }
        bytes += read;
        if bytes > 64 * 1024 {
            return Err(socket_error());
        }
    }
}

fn socket_error() -> Error {
    Error::new(
        ErrorCode::from_static("postgresql.connection"),
        sqarvo_common::ErrorCategory::Unavailable,
        "PostgreSQL TCP connection is unavailable",
    )
}

async fn connect_with<T: TlsConnect<Wire<TcpStream>>>(
    config: &Config,
    socket: Wire<TcpStream>,
    tls: T,
) -> Result<(Client, tokio::task::JoinHandle<()>, Arc<AtomicBool>)>
where
    T::Stream: Send + Unpin + 'static,
    T::Future: Send,
{
    let (client, mut connection) = config
        .connect_raw(socket, tls)
        .await
        .map_err(|error| postgres(&error))?;
    let initial = connection.parameter("standard_conforming_strings") == Some("on");
    let standard_strings = Arc::new(AtomicBool::new(initial));
    let observed = standard_strings.clone();
    let task = tokio::spawn(quiet(async move {
        // Poll instead of using the Connection future, which logs raw server notices.
        while let Some(Ok(_)) = std::future::poll_fn(|cx| {
            let result = connection.poll_message(cx);
            observed.store(
                connection.parameter("standard_conforming_strings") == Some("on"),
                Ordering::Release,
            );
            result
        })
        .await
        {}
    }));
    Ok((client, task, standard_strings))
}

/// The applications route the log facade through tracing. Suppress native
/// diagnostics in this task scope because tokio-postgres logs SQL and bindings.
pub(crate) async fn quiet<F: Future>(future: F) -> F::Output {
    future
        .with_subscriber(tracing::subscriber::NoSubscriber::default())
        .await
}
