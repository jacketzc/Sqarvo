//! Own an ordinary Execute from registration until the RPC accepts its reply.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId};
use sqarvo_connection::{RowChangeBatches, SessionHandle, SessionManager, manager::QueryExecution};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::{ExecuteRequest, ExecutionStart};
use sqarvo_query_engine::QueryRegistry;
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use tonic::Status;

use crate::error::to_status;
use crate::proto::services::v1::ExecuteQueryResponse;
use crate::services::connection::disconnect_session;
use crate::services::mapping;

const SETTLEMENT_LIMIT: Duration = Duration::from_secs(5);

pub(super) struct ExecuteOwner {
    sessions: Arc<SessionManager>,
    batches: Arc<RowChangeBatches>,
    registration: Registration,
    request: ExecuteRequest,
    stopping: CancellationToken,
    script: bool,
}

struct Registration {
    queries: Arc<QueryRegistry>,
    id: QueryId,
    handed_off: bool,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if !self.handed_off {
            let _ = self.queries.complete(&self.id);
        }
    }
}

struct Prepared {
    response: ExecuteQueryResponse,
    pending: HashSet<u32>,
    accepted: oneshot::Sender<()>,
}

impl ExecuteOwner {
    pub(super) fn new(
        sessions: Arc<SessionManager>,
        queries: Arc<QueryRegistry>,
        batches: Arc<RowChangeBatches>,
        request: ExecuteRequest,
        stopping: CancellationToken,
        script: bool,
    ) -> Self {
        Self {
            registration: Registration {
                queries,
                id: request.query_id,
                handed_off: false,
            },
            sessions,
            batches,
            request,
            stopping,
            script,
        }
    }

    pub(super) async fn reply(
        self,
        handle: SessionHandle,
        catalog: Option<String>,
        limit: Option<Duration>,
    ) -> Result<ExecuteQueryResponse, Status> {
        let deadline = limit.map(|limit| Instant::now() + limit);
        let queries = Arc::clone(&self.registration.queries);
        let id = self.registration.id;
        let (send, receive) = oneshot::channel();
        let (fail, failed) = oneshot::channel();
        tokio::spawn(self.run(handle.clone(), catalog, send, fail));

        let receive_reply = async {
            match receive.await {
                Ok(prepared) => Ok(prepared),
                Err(_) => Err(failed.await.unwrap_or_else(|_| task_failed())),
            }
        };
        let prepared = if let Some(deadline) = deadline {
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => {
                    return Err(Status::deadline_exceeded("The query timed out. Cancellation was requested"));
                }
                reply = receive_reply => reply?,
            }
        } else {
            receive_reply.await?
        };

        // No suspension between accepting the cursor and returning it to Tonic.
        if handle.is_disconnecting() {
            return Err(disconnected());
        }
        if !queries.publish_execution(&id, prepared.pending) {
            return Err(cancelled());
        }
        if prepared.accepted.send(()).is_err() {
            let _ = queries.complete(&id);
            return Err(disconnected());
        }
        Ok(prepared.response)
    }

    async fn run(
        mut self,
        handle: SessionHandle,
        catalog: Option<String>,
        mut send: oneshot::Sender<Prepared>,
        fail: oneshot::Sender<Status>,
    ) {
        let lease = tokio::select! {
            biased;
            status = wait_for_stop(&handle, &self.stopping, &mut send) => Err(status),
            result = handle.lock_query() => result.map_err(to_status),
        };
        let mut lease = match lease {
            Ok(lease) => lease,
            Err(status) => {
                drop(self.registration);
                let _ = fail.send(status);
                return;
            }
        };

        let result = AssertUnwindSafe(run_query(
            &mut lease,
            &handle,
            self.request,
            (catalog.as_deref(), self.script),
            &self.stopping,
            send,
        ))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(task_failed()));
        let retired = lease.retire_unsettled();
        drop(lease);

        if retired {
            let session = handle.summary();
            let close = || {
                disconnect_session(
                    &self.sessions,
                    &self.registration.queries,
                    &self.batches,
                    &session.connection_id,
                    Some(session.session_id),
                )
            };
            // Q1 keeps the session registered if an actor reports a failed join
            // on the first close, allowing a second attempt to confirm release.
            if close().await.is_err()
                && let Err(pending) = close().await
            {
                let code = pending.code();
                let _ = fail.send(result.err().unwrap_or_else(|| to_status(pending)));
                // Keep the same cleanup owner and its query slot while the driver
                // drains. A native exit wakes this task once, even after the RPC ends.
                if handle.wait_unsettled_operation_retired().await {
                    if let Err(error) = close().await {
                        tracing::warn!(session = %session.session_id, code = %error.code(), "Could not finish cleanup of the retired query session");
                    }
                } else {
                    tracing::warn!(session = %session.session_id, %code, "Could not confirm retirement of the query session");
                }
                return;
            }
        }

        self.registration.handed_off = result.is_ok();
        drop(self.registration);
        if let Err(status) = result {
            let _ = fail.send(status);
        }
    }
}

async fn run_query(
    lease: &mut QueryExecution<'_>,
    handle: &SessionHandle,
    request: ExecuteRequest,
    (catalog, script): (Option<&str>, bool),
    stopping: &CancellationToken,
    mut send: oneshot::Sender<Prepared>,
) -> Result<(), Status> {
    let id = request.query_id;
    let cancel = QueryCancellation::new(id);
    let (result, stop) = {
        let work = lease.execute(request, catalog, cancel.clone(), script);
        tokio::pin!(work);
        tokio::select! {
            biased;
            reason = wait_for_stop(handle, stopping, &mut send) => {
                // Revoke queued work before interrupting the exact query ID.
                // Hold the lease until both the command and cancellation settle,
                // so a late native interrupt cannot strike the next command.
                cancel.cancel();
                let result = timeout(SETTLEMENT_LIMIT, async {
                    let (result, _) = tokio::join!(work, handle.cancel(&id));
                    result
                })
                .await
                .map_err(|_| reason.clone())?;
                (result, Some(reason))
            }
            result = &mut work => (result, None),
        }
    };

    let start = match result {
        Ok(start) => start,
        Err(error) => {
            if error.code() != ErrorCode::SESSION_NOT_FOUND {
                lease.settled();
            }
            return Err(stop.unwrap_or_else(|| to_status(error)));
        }
    };

    let handoff = match stop {
        Some(status) => Err(status),
        None => handoff(handle, &id, start, stopping, send).await,
    };
    if handoff.is_ok()
        || matches!(
            timeout(SETTLEMENT_LIMIT, lease.discard(&id)).await,
            Ok(Ok(()))
        )
    {
        lease.settled();
    }
    // An unconfirmed release leaves the lease armed for retirement.
    handoff
}

async fn handoff(
    handle: &SessionHandle,
    id: &QueryId,
    start: ExecutionStart,
    stopping: &CancellationToken,
    send: oneshot::Sender<Prepared>,
) -> Result<(), Status> {
    let mut pending: HashSet<u32> = start
        .statements
        .iter()
        .filter(|statement| statement.has_result_set)
        .map(|statement| statement.index)
        .collect();
    if let Some(batch) = &start.first_batch
        && !batch.has_more
    {
        pending.remove(&batch.statement_index);
    }
    let response = mapping::execute_response(*id, &start)?;
    drop(start);
    let (accepted, wait) = oneshot::channel();
    send.send(Prepared {
        response,
        pending,
        accepted,
    })
    .map_err(|_| cancelled())?;
    tokio::select! {
        biased;
        result = wait => result.map_err(|_| cancelled()),
        () = stopping.cancelled() => Err(cancelled()),
        () = handle.disconnecting() => Err(disconnected()),
    }
}

async fn wait_for_stop(
    handle: &SessionHandle,
    stopping: &CancellationToken,
    send: &mut oneshot::Sender<Prepared>,
) -> Status {
    tokio::select! {
        biased;
        () = handle.disconnecting() => disconnected(),
        () = stopping.cancelled() => cancelled(),
        () = send.closed() => cancelled(),
    }
}

fn cancelled() -> Status {
    to_status(Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The query was cancelled",
    ))
}

fn disconnected() -> Status {
    to_status(Error::not_found(
        ErrorCode::SESSION_NOT_FOUND,
        "Session is disconnecting",
    ))
}

fn task_failed() -> Status {
    Status::internal("The query execution task ended unexpectedly")
}
