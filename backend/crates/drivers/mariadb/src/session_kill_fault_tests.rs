use std::io::{self, ErrorKind};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use super::retirement_tests::{fixture, launch_sleep, wait_for_native_sql};
use super::*;

#[derive(Clone, Copy, Debug)]
enum Fault {
    WithholdAcknowledgment,
    DisconnectBeforeForwarding,
    Rejected,
    AcknowledgedButRunning,
}

#[derive(Clone, Copy)]
enum QueryPhase {
    Execution,
    CursorClose,
    BetweenBatches,
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn kill_acknowledgment_timeout_retires_both_transports() {
    assert_transport_retirement(Fault::WithholdAcknowledgment, QueryPhase::Execution).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn undelivered_kill_retires_both_transports() {
    assert_transport_retirement(Fault::DisconnectBeforeForwarding, QueryPhase::Execution).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn cursor_close_with_undelivered_kill_retires_both_transports() {
    assert_transport_retirement(Fault::DisconnectBeforeForwarding, QueryPhase::CursorClose).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn rejected_kill_retires_both_transports() {
    assert_transport_retirement(Fault::Rejected, QueryPhase::Execution).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn acknowledged_kill_that_does_not_settle_retires_both_transports() {
    assert_transport_retirement(Fault::AcknowledgedButRunning, QueryPhase::Execution).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn cancel_interrupts_a_blocked_fetch_and_releases_the_physical_session() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (params, secret) = fixture();
        let session = Arc::new(
            MariaDbSession::connect(MariaDbConfig::from_params(&params, Some(&secret)).unwrap())
                .await
                .unwrap(),
        );
        let query_id = QueryId::new();
        let sql = "SELECT REPEAT('x', 32768) FROM \
                   (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3) AS numbers \
                   WHERE IF(n = 3, SLEEP(60) = 0, TRUE)";
        let batch = session
            .execute(ExecuteRequest {
                query_id,
                sql: sql.into(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .unwrap()
            .first_batch
            .unwrap();
        assert!(batch.has_more);
        let fetching = tokio::spawn({
            let session = Arc::clone(&session);
            async move {
                session
                    .fetch(&query_id, 0, batch.next_cursor.as_deref(), 2)
                    .await
            }
        });
        while !session.state.fetch_active.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        session.cancel(&query_id).await.unwrap();
        let error = fetching.await.unwrap().unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
        let next = session
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: "SELECT 7".into(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .unwrap()
            .first_batch
            .unwrap();
        assert_eq!(next.rows[0][0].value, Value::Int(7));
        session.close().await.unwrap();
    })
    .await
    .expect("the blocked native fetch was cancelled within its deadline");
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn cancel_between_batches_stops_the_native_producer() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (params, secret) = fixture();
        let config = MariaDbConfig::from_params(&params, Some(&secret)).unwrap();
        let mut observer = Conn::new(config.opts.clone()).await.unwrap();
        let session = MariaDbSession::connect(config).await.unwrap();
        let connection_id = session.control.connection_id;
        let query_id = QueryId::new();
        let sql = "SELECT REPEAT('x', 32768) FROM \
                   (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3) AS numbers \
                   WHERE IF(n = 3, SLEEP(60) = 0, TRUE)";
        let first = session
            .execute(ExecuteRequest {
                query_id,
                sql: sql.into(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .unwrap()
            .first_batch
            .unwrap();
        assert!(first.has_more);
        wait_for_native_sql(&mut observer, connection_id, sql).await;
        assert!(!session.state.fetch_active.load(Ordering::SeqCst));
        session.cancel(&query_id).await.unwrap();
        tokio::time::sleep(KILL_SETTLEMENT_LIMIT + Duration::from_millis(100)).await;
        let command: Option<String> = observer
            .exec_first(
                "SELECT COMMAND FROM information_schema.PROCESSLIST WHERE ID = ?",
                (connection_id,),
            )
            .await
            .unwrap();
        assert_eq!(command.as_deref(), Some("Sleep"));
        let error = session
            .fetch(&query_id, 0, first.next_cursor.as_deref(), 1)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
        let next = session
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: "SELECT 7".into(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .unwrap()
            .first_batch
            .unwrap();
        assert_eq!(next.rows[0][0].value, Value::Int(7));
        session.close().await.unwrap();
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("cancellation stopped the producer without retiring the between-batch session");
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn acknowledged_kill_between_batches_retires_a_still_running_producer() {
    assert_transport_retirement(Fault::AcknowledgedButRunning, QueryPhase::BetweenBatches).await;
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn late_native_kill_does_not_retire_a_buffered_script_session() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (params, secret) = fixture();
        let config = MariaDbConfig::from_params(&params, Some(&secret)).unwrap();
        let mut observer = Conn::new(config.opts.clone()).await.unwrap();
        let session = Arc::new(MariaDbSession::connect(config).await.unwrap());
        let control_slot = session.control.conn.lock().await;
        let query_id = QueryId::new();
        let running = tokio::spawn({
            let session = Arc::clone(&session);
            async move {
                session
                    .execute(ExecuteRequest {
                        query_id,
                        sql: "SELECT 1 AS n UNION ALL SELECT 2; SELECT SLEEP(1)".into(),
                        max_rows: Some(1),
                        timeout: None,
                    })
                    .await
            }
        });
        wait_for_native_sql(
            &mut observer,
            session.control.connection_id,
            "SELECT SLEEP(1)",
        )
        .await;
        let ticket = session.state.active().unwrap();
        let cancellation = tokio::spawn({
            let control = Arc::clone(&session.control);
            async move { control.kill_active(&ticket).await }
        });
        let first = running.await.unwrap().unwrap().first_batch.unwrap();
        assert!(first.has_more);
        assert!(session.state.buffered_results.load(Ordering::SeqCst));
        drop(control_slot);
        cancellation.await.unwrap().unwrap();
        tokio::time::sleep(KILL_SETTLEMENT_LIMIT + Duration::from_millis(100)).await;
        let next = session
            .fetch(&query_id, 0, first.next_cursor.as_deref(), 1)
            .await
            .unwrap();
        assert_eq!(next.rows[0][0].value, Value::Int(2));
        session.close_query(&query_id).await.unwrap();
        session.close().await.unwrap();
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("the buffered script remains readable past the native KILL settlement window");
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn additional_native_script_sets_cannot_be_published_as_complete() {
    tokio::time::timeout(Duration::from_secs(12), async {
        const CALL: &str = "CALL d02_multi_result_probe()";
        const MISMATCH: ErrorCode = ErrorCode::from_static("query.result_set_mismatch");

        let (params, secret) = fixture();
        let config = MariaDbConfig::from_params(&params, Some(&secret)).unwrap();
        let mut observer = Conn::new(config.opts.clone()).await.unwrap();
        observer
            .query_drop(
                "CREATE PROCEDURE d02_multi_result_probe() BEGIN SELECT 1; SELECT 2; SELECT 3; END",
            )
            .await
            .unwrap();
        for statement in [CALL, "CALL d02_multi_result_probe(); SELECT 7"] {
            let session = MariaDbSession::connect(
                MariaDbConfig::from_params(&params, Some(&secret)).unwrap(),
            )
            .await
            .unwrap();
            let outcome = session
                .execute(ExecuteRequest {
                    query_id: QueryId::new(),
                    sql: statement.into(),
                    max_rows: Some(1),
                    timeout: None,
                })
                .await;
            assert_eq!(outcome.unwrap_err().code(), MISMATCH);
            assert!(session.wait_unsettled_operation_retired().await);
            session.close().await.unwrap();
        }
        let session = MariaDbSession::connect(config).await.unwrap();
        let outcome = session
            .execute_parameterized(ParameterizedExecuteRequest {
                query_id: QueryId::new(),
                sql: CALL.into(),
                params: Vec::new(),
                max_rows: Some(1),
                timeout: None,
            })
            .await;
        assert_eq!(outcome.unwrap_err().code(), MISMATCH);
        assert!(session.wait_unsettled_operation_retired().await);
        session.close().await.unwrap();
        let independent: Option<u8> = observer.query_first("SELECT 42").await.unwrap();
        assert_eq!(independent, Some(42));
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("unmatched native results cannot leave the physical connection in use");
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn cancelled_last_batch_with_an_extra_result_retires_the_connection() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let (params, secret) = fixture();
        let config = MariaDbConfig::from_params(&params, Some(&secret)).unwrap();
        let mut observer = Conn::new(config.opts.clone()).await.unwrap();
        observer
            .query_drop(
                "CREATE PROCEDURE d02_cancel_terminal_call() BEGIN
                    SELECT REPEAT('x', 32768)
                        FROM (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3) AS numbers
                        WHERE IF(n = 3, SLEEP(1) = 0, TRUE);
                    SELECT 99;
                 END",
            )
            .await
            .unwrap();
        let session = Arc::new(MariaDbSession::connect(config).await.unwrap());
        let query_id = QueryId::new();
        let first = session
            .execute(ExecuteRequest {
                query_id,
                sql: "CALL d02_cancel_terminal_call()".into(),
                max_rows: Some(1),
                timeout: None,
            })
            .await
            .unwrap()
            .first_batch
            .unwrap();
        assert!(first.has_more);
        let held_control = session.control.conn.lock().await;
        let fetch = tokio::spawn({
            let session = Arc::clone(&session);
            async move {
                session
                    .fetch(&query_id, 0, first.next_cursor.as_deref(), 3)
                    .await
            }
        });
        while !session.state.fetch_active.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        let cancelling = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.cancel(&query_id).await }
        });
        while !session.state.is_cancelled() {
            tokio::task::yield_now().await;
        }
        // The server completes the first result before the delayed KILL can be
        // sent. An extra result is still pending on the native connection.
        assert_eq!(
            fetch.await.unwrap().unwrap_err().code(),
            ErrorCode::QUERY_CANCELLED
        );
        drop(held_control);
        cancelling.await.unwrap().unwrap();
        assert!(session.wait_unsettled_operation_retired().await);
        session.close().await.unwrap();
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("cancellation and last-batch protocol settlement finish within the test deadline");
}

async fn assert_transport_retirement(fault: Fault, phase: QueryPhase) {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (mut params, secret) = fixture();
        let native = MariaDbConfig::from_params(&params, Some(&secret)).unwrap();
        let mut observer = Conn::new(native.opts).await.unwrap();
        let upstream = params.port;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        params.port = listener.local_addr().unwrap().port();
        params
            .properties
            .insert("connect_timeout_ms".into(), "2000".into());
        let relay = tokio::spawn(async move {
            let (data, _) = listener.accept().await?;
            let data = forward_data(data, upstream);
            let control = async {
                let (control, _) = listener.accept().await?;
                fail_control(control, upstream, fault).await
            };
            tokio::try_join!(data, control)
        });

        let session = Arc::new(
            MariaDbSession::connect(MariaDbConfig::from_params(&params, Some(&secret)).unwrap())
                .await
                .unwrap(),
        );
        let query_id = QueryId::new();
        let connection_id = session.control.connection_id;
        let query = if matches!(phase, QueryPhase::Execution) {
            let query = launch_sleep(&session, query_id, "SELECT 1; SELECT SLEEP(60)");
            wait_for_native_sql(&mut observer, connection_id, "SELECT SLEEP(60)").await;
            Some(query)
        } else {
            // Two large rows let the first page reach the client while the
            // final row is still sleeping on the server.
            let sql = "SELECT REPEAT('x', 32768) FROM \
                       (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3) AS numbers \
                       WHERE IF(n = 3, SLEEP(60) = 0, TRUE)";
            let first = session
                .execute(ExecuteRequest {
                    query_id,
                    sql: sql.into(),
                    max_rows: Some(1),
                    timeout: None,
                })
                .await
                .unwrap();
            assert!(first.first_batch.unwrap().has_more);
            wait_for_native_sql(&mut observer, connection_id, sql).await;
            None
        };
        let cancelled = if matches!(phase, QueryPhase::CursorClose) {
            session.close_query(&query_id).await
        } else {
            session.cancel(&query_id).await
        };
        match fault {
            Fault::WithholdAcknowledgment => {
                assert_eq!(cancelled.unwrap_err().code(), crate::error::CONNECT_TIMEOUT);
            }
            Fault::DisconnectBeforeForwarding => {
                let error = cancelled.unwrap_err();
                assert_eq!(error.category(), ErrorCategory::Unavailable);
                assert_ne!(error.code(), crate::error::CONNECT_TIMEOUT);
            }
            Fault::Rejected => assert!(cancelled.is_err()),
            Fault::AcknowledgedButRunning => cancelled.unwrap(),
        }

        // Wait before explicitly closing the session. The canceled operation
        // itself must retire both streams while the long query is outstanding.
        tokio::time::timeout(Duration::from_secs(6), relay)
            .await
            .expect("the data and control sockets close without draining SQL")
            .unwrap()
            .unwrap();
        if let Some(query) = query {
            assert!(query.await.unwrap().is_err());
        }
        assert!(session.wait_unsettled_operation_retired().await);
        session.close().await.unwrap();

        // The server may still be waiting to write to the closed data socket.
        // Clean up only the test's own query via the independent observer.
        if let Err(error) = observer
            .query_drop(format!("KILL CONNECTION {connection_id}"))
            .await
        {
            assert_eq!(server_code(&error), Some(1094));
        }
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("both native transports retire before the test deadline");
}

async fn forward_data(client: TcpStream, upstream: u16) -> io::Result<()> {
    let server = TcpStream::connect(("127.0.0.1", upstream)).await?;
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    tokio::select! {
        result = tokio::io::copy(&mut client_read, &mut server_write) => {
            result?;
            println!("query transport reached client EOF");
            Ok(())
        }
        result = tokio::io::copy(&mut server_read, &mut client_write) => {
            result?;
            Err(io::Error::new(ErrorKind::UnexpectedEof, "data server closed before the client"))
        }
    }
}

async fn fail_control(client: TcpStream, upstream: u16, fault: Fault) -> io::Result<()> {
    let server = TcpStream::connect(("127.0.0.1", upstream)).await?;
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let intercepted = AtomicBool::new(false);
    let disconnect = Notify::new();
    let commands = async {
        while let Some(frame) = read_frame(&mut client_read).await? {
            if frame[4..].starts_with(b"\x03KILL QUERY ") {
                assert!(!intercepted.swap(true, Ordering::SeqCst));
                if !matches!(fault, Fault::WithholdAcknowledgment) {
                    println!("KILL QUERY intercepted before forwarding");
                    disconnect.notify_one();
                    continue;
                }
            }
            server_write.write_all(&frame).await?;
        }
        assert!(intercepted.load(Ordering::SeqCst));
        println!("control transport reached client EOF");
        Ok::<(), io::Error>(())
    };
    let reply_held = AtomicBool::new(false);
    let responses = async {
        loop {
            tokio::select! {
                biased;
                () = disconnect.notified() => {
                    match fault {
                        Fault::DisconnectBeforeForwarding => client_write.shutdown().await?,
                        Fault::Rejected => {
                            let payload = b"\xff\x47\x04#HY000Synthetic KILL refusal";
                            client_write.write_all(&[u8::try_from(payload.len()).unwrap(), 0, 0, 1]).await?;
                            client_write.write_all(payload).await?;
                        }
                        Fault::AcknowledgedButRunning => {
                            client_write.write_all(b"\x07\x00\x00\x01\x00\x00\x00\x02\x00\x00\x00").await?;
                        }
                        Fault::WithholdAcknowledgment => unreachable!(),
                    }
                    // Keep watching the other half for client EOF.
                    return std::future::pending::<io::Result<()>>().await;
                }
                response = read_frame(&mut server_read) => {
                    let frame = response?.ok_or_else(|| io::Error::new(
                        ErrorKind::UnexpectedEof, "control server closed before the client"
                    ))?;
                    if intercepted.load(Ordering::SeqCst) {
                        assert!(matches!(fault, Fault::WithholdAcknowledgment));
                        assert_eq!(frame.get(4), Some(&0), "the server acknowledged KILL QUERY");
                        assert!(!reply_held.swap(true, Ordering::SeqCst));
                        println!("KILL QUERY reached MySQL and its OK packet was withheld");
                    } else {
                        client_write.write_all(&frame).await?;
                    }
                }
            }
        }
    };
    tokio::select! {
        result = commands => result?,
        result = responses => result?,
    }
    if matches!(fault, Fault::WithholdAcknowledgment) {
        assert!(reply_held.load(Ordering::SeqCst));
    }
    Ok(())
}

/// Read one plaintext frame from the synthetic fixture, keeping its header.
async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    if reader.read(&mut header[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).await?;
    let length = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
    if length > 64 * 1024 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "unexpected fixture packet size",
        ));
    }
    let mut frame = Vec::from(header);
    frame.resize(header.len() + length, 0);
    reader.read_exact(&mut frame[header.len()..]).await?;
    Ok(Some(frame))
}
