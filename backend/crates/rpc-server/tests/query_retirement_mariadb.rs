//! Check automatic Execute retirement against a disposable native server.

use std::sync::Arc;
use std::time::Duration;

use sqarvo_common::QueryId;
use sqarvo_connection::{RowChangeBatches, SessionManager};
use sqarvo_driver_api::RowChangeCancel;
use sqarvo_drivers::DriverRegistry;
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::proto::services::v1::connection_service_server::ConnectionService;
use sqarvo_rpc_server::proto::services::v1::query_service_server::QueryService;
use sqarvo_rpc_server::proto::services::v1::{
    ConnectRequest, ConnectionParams, ExecuteQueryRequest, TlsMode,
};
use sqarvo_rpc_server::services::{ConnectionServiceImpl, QueryServiceImpl};
use tokio::io::{self, AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tonic::Request;

const TEST_LIMIT: Duration = Duration::from_secs(20);
const LATER_ROW: &[u8] = b"\x0bq2_last_row";

#[tokio::test]
#[ignore = "requires an isolated MariaDB fixture on SQARVO_Q2_QUERY_MARIA_PORT"]
async fn retirement_reaps_session_and_control_socket_after_both_close_waits() {
    timeout(TEST_LIMIT, assert_retirement()).await.unwrap();
}

async fn assert_retirement() {
    let port: u16 = std::env::var("SQARVO_Q2_QUERY_MARIA_PORT")
        .expect("isolated MariaDB fixture port")
        .parse()
        .unwrap();
    let relay = Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap());
    let relay_port = relay.local_addr().unwrap().port();
    let (blocked, wait_blocked) = oneshot::channel();
    let (release, wait_release) = oneshot::channel();
    let data_socket = tokio::spawn(relay_data(Arc::clone(&relay), port, blocked, wait_release));

    let drivers = Arc::new(DriverRegistry::with_builtin_drivers());
    let sessions = Arc::new(SessionManager::new(drivers));
    let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
    let batches = Arc::new(RowChangeBatches::with_default_limit());
    let connections = ConnectionServiceImpl::new(
        Arc::clone(&sessions),
        Arc::clone(&queries),
        Arc::clone(&batches),
    );
    let query = QueryServiceImpl::with_batches(
        Arc::clone(&sessions),
        Arc::clone(&queries),
        Arc::clone(&batches),
    );
    let session = connections
        .connect(Request::new(ConnectRequest {
            params: Some(ConnectionParams {
                driver_id: "mariadb".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: u32::from(relay_port),
                username: "q2_query".to_owned(),
                tls_mode: TlsMode::Disabled as i32,
                ..ConnectionParams::default()
            }),
            ..ConnectRequest::default()
        }))
        .await
        .unwrap()
        .into_inner();

    let batch = RowChangeCancel::new();
    batches
        .register(
            QueryId::new(),
            session.session_id.parse().unwrap(),
            Some(batch.clone()),
        )
        .unwrap();
    let mut request = Box::pin(query.execute(Request::new(ExecuteQueryRequest {
        session_id: session.session_id,
        sql: "SELECT 1; SELECT 2; SELECT 'q2_last_row'".to_owned(),
        ..ExecuteQueryRequest::default()
    })));
    tokio::select! {
        result = &mut request => panic!("Execute finished before the relay blocked: {result:?}"),
        blocked = wait_blocked => blocked.unwrap(),
    }

    let (control_open, wait_control_open) = oneshot::channel();
    let control_socket = tokio::spawn(async move {
        let (mut client, _) = relay.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        control_open.send(()).unwrap();
        io::copy_bidirectional(&mut client, &mut server)
            .await
            .unwrap();
    });
    drop(request);
    wait_control_open.await.unwrap();

    // The exact connection is unavailable for new work, but the held result
    // prevents both five-second close waits from acknowledging it.
    while sessions.cleanup_failure_count() < 2 {
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sessions.active_count().await, 0);
    assert_eq!(queries.active(), 1);
    assert!(!batch.is_cancelled());
    assert!(!data_socket.is_finished());
    assert!(!control_socket.is_finished());

    release.send(()).unwrap();
    data_socket.await.unwrap();
    control_socket.await.unwrap();

    // Registry cleanup runs after the manager has confirmed the physical close
    // and removed the session. No Disconnect call participates in this test.
    while queries.active() != 0 || batches.active() != 0 {
        sleep(Duration::from_millis(10)).await;
    }
    assert!(batch.is_cancelled());
    assert_eq!(sessions.cleanup_failure_count(), 2);
}

async fn relay_data(
    relay: Arc<TcpListener>,
    port: u16,
    blocked: oneshot::Sender<()>,
    wait_release: oneshot::Receiver<()>,
) {
    let (client, _) = relay.accept().await.unwrap();
    let server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut client_read, client_write) = client.into_split();
    let (server_read, mut server_write) = server.into_split();
    tokio::join!(
        async {
            io::copy(&mut client_read, &mut server_write).await.unwrap();
            server_write.shutdown().await.unwrap();
        },
        hold_later_row(server_read, client_write, blocked, wait_release),
    );
}

async fn hold_later_row(
    mut server: OwnedReadHalf,
    mut client: OwnedWriteHalf,
    blocked: oneshot::Sender<()>,
    wait_release: oneshot::Receiver<()>,
) {
    let mut gate = Some((blocked, wait_release));
    loop {
        let mut header = [0; 4];
        if let Err(error) = server.read_exact(&mut header).await {
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
            client.shutdown().await.unwrap();
            return;
        }
        let length = u32::from_le_bytes([header[0], header[1], header[2], 0]);
        let mut payload = vec![0; length as usize];
        server.read_exact(&mut payload).await.unwrap();
        if payload == LATER_ROW
            && let Some((blocked, wait_release)) = gate.take()
        {
            blocked.send(()).unwrap();
            wait_release.await.unwrap();
        }
        client.write_all(&header).await.unwrap();
        client.write_all(&payload).await.unwrap();
    }
}
