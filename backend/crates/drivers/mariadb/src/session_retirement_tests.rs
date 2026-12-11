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
