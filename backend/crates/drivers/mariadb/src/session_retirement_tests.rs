use super::*;

const TEST_LIMIT: Duration = Duration::from_secs(8);

fn session_with_actor(sender: mpsc::Sender<Command>, join: JoinHandle<()>) -> MariaDbSession {
    MariaDbSession {
        engine: Engine::MariaDb,
        table_action_domain: None,
        session_id: SessionId::new(),
        descending_indexes: false,
        view_preview: false,
        sender,
        closed: AtomicBool::new(false),
        actor_abort: join.abort_handle(),
        close_requested: OnceCell::new(),
        join: AsyncMutex::new(Some(join)),
        state: Arc::new(SharedState::default()),
        control: Arc::new(ControlPlane {
            opts: Opts::default(),
            connection_id: 0,
            connect_timeout: TEST_LIMIT,
            mysql_server_uuid: None,
            conn: AsyncMutex::new(None),
            kill_dispatch: AsyncMutex::new(()),
        }),
    }
}

#[tokio::test]
async fn lost_catalog_reply_reports_worker_exit() {
    let (sender, mut commands) = mpsc::channel(1);
    let actor = tokio::spawn(async move {
        let Some(Command::UseCatalog { catalog, reply }) = commands.recv().await else {
            panic!("expected a catalog switch command");
        };
        assert_eq!(catalog, "synthetic");
        drop(reply);
    });
    let session = session_with_actor(sender, actor);

    let error = session.use_catalog("synthetic").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::SESSION_NOT_FOUND);
    session.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires the disposable MySQL plaintext fixture"]
async fn late_cancel_cannot_interrupt_the_next_physical_query() {
    tokio::time::timeout(TEST_LIMIT, async {
        use sqarvo_driver_api::{ConnectionParams, Secret, TlsMode};

        let params = ConnectionParams {
            driver_id: "mysql".parse().unwrap(),
            host: "127.0.0.1".into(),
            port: std::env::var("SQARVO_TEST_MYSQL_NO_TLS_PORT")
                .expect("disposable MySQL plaintext fixture")
                .parse()
                .unwrap(),
            database: Some("sqarvo_d02".into()),
            username: Some("d02_fixture".into()),
            credential_ref: None,
            tls: TlsMode::Disabled,
            tls_server_name: None,
            properties: std::collections::BTreeMap::new(),
        };
        let secret = Secret::new(std::env::var("SQARVO_TEST_MYSQL_PASSWORD").unwrap());
        let session = Arc::new(
            MariaDbSession::connect(MariaDbConfig::from_params(&params, Some(&secret)).unwrap())
                .await
                .unwrap(),
        );
        let mut observer = Conn::new(session.control.opts.clone()).await.unwrap();
        let target_id = session.control.connection_id;
        let control_slot = session.control.conn.lock().await;
        let first_id = QueryId::new();
        let first = launch_sleep(&session, first_id, "SELECT SLEEP(1)");
        wait_for_native_sql(&mut observer, target_id, "SELECT SLEEP(1)").await;

        let cancellation = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.cancel(&first_id).await }
        });
        while !session.state.is_cancelled() {
            tokio::task::yield_now().await;
        }
        let _ = first.await.unwrap();

        // The same public ID also must not match a later execution generation.
        let second = launch_sleep(&session, first_id, "SELECT SLEEP(2)");
        wait_for_native_sql(&mut observer, target_id, "SELECT SLEEP(2)").await;
        drop(control_slot);
        cancellation.await.unwrap().unwrap();
        let result = second.await.unwrap().unwrap();
        assert_eq!(result.first_batch.unwrap().rows[0][0].value, Value::Int(0));

        session.close().await.unwrap();
        observer.disconnect().await.unwrap();
    })
    .await
    .expect("the cancellation race completes on the disposable fixture");
}

fn launch_sleep(
    session: &Arc<MariaDbSession>,
    query_id: QueryId,
    sql: &'static str,
) -> JoinHandle<Result<ExecutionStart>> {
    let session = Arc::clone(session);
    tokio::spawn(async move {
        session
            .execute(ExecuteRequest {
                query_id,
                sql: sql.into(),
                max_rows: None,
                timeout: None,
            })
            .await
    })
}

async fn wait_for_native_sql(observer: &mut Conn, target_id: u32, sql: &str) {
    loop {
        let running: Option<bool> = observer
            .exec_first(
                "SELECT EXISTS(SELECT 1 FROM information_schema.PROCESSLIST \
                  WHERE ID = ? AND INFO = ?)",
                (target_id, sql),
            )
            .await
            .unwrap();
        if running == Some(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
