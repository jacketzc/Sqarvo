//! Drop unpooled connections outside Tokio when native ownership is retired.

use std::sync::OnceLock;

use mysql_async::Conn;
use sqarvo_common::{Error, Result};
use tokio::sync::{mpsc, oneshot};

struct CloseRequest {
    conn: Conn,
    closed: oneshot::Sender<()>,
}

pub(crate) struct NativeCloser(mpsc::Sender<CloseRequest>);

impl NativeCloser {
    pub(crate) fn shared() -> Result<&'static Self> {
        static CLOSER: OnceLock<std::io::Result<NativeCloser>> = OnceLock::new();
        CLOSER
            .get_or_init(|| {
                let (sender, mut receiver) = mpsc::channel::<CloseRequest>(32);
                // mysql_async 0.37 uses Handle::try_current in Conn::drop to
                // spawn an unbounded drain of dirty results. This worker has
                // no Tokio context, so dropping Conn closes its socket without
                // waiting for any SQL response, even between result sets.
                std::thread::Builder::new()
                    .name("sqarvo-mysql-close".into())
                    .spawn(move || {
                        while let Some(CloseRequest { conn, closed }) = receiver.blocking_recv() {
                            drop(conn);
                            let _ = closed.send(());
                        }
                    })?;
                Ok(Self(sender))
            })
            .as_ref()
            .map_err(|error| {
                Error::internal("Could not start the database transport cleanup worker")
                    .with_source(std::io::Error::from(error.kind()))
            })
    }

    pub(crate) async fn close(&self, conn: Conn) -> Result<()> {
        let (closed, wait) = oneshot::channel();
        self.0
            .send(CloseRequest { conn, closed })
            .await
            .map_err(|_| Error::internal("The database transport cleanup worker stopped"))?;
        wait.await
            .map_err(|_| Error::internal("The database transport closure was not acknowledged"))
    }
}
