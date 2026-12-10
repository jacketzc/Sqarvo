//! Exclusive read-only table snapshot on the source session.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result};
use sqarvo_driver_api::metadata::MetadataRead;
use sqarvo_driver_api::{
    BrowseOptions, DriverSession, ObjectKind, ObjectRef, PageRequest, RowOrder, SortDirection,
    SortKey, TablePage,
};
use tokio::time::Instant;

use super::{SessionHandle, lock_transactions};

const SNAPSHOT_LIMIT: Duration = Duration::from_secs(900);
const NATIVE_LIMIT: Duration = Duration::from_secs(8);
const CLEANUP_LIMIT: Duration = Duration::from_secs(3);
const CONSUMER_IDLE_LIMIT: Duration = Duration::from_secs(30);

/// One bounded page and the optional native definition from the same snapshot.
pub struct TableSnapshotPage {
    /// Page columns and rows in stable export order.
    pub data: TablePage,
    /// Requested native definition on the first page only.
    pub ddl: Option<String>,
}

impl SessionHandle {
    /// Read an ordinary table under a driver-verified snapshot. Returns `true`
    /// only after all pages were accepted and the read transaction was released.
    pub async fn read_table_snapshot<F: Future<Output = bool> + Send>(
        &self,
        object: &ObjectRef,
        page: PageRequest,
        options: BrowseOptions,
        include_ddl: bool,
        stop: impl Future<Output = ()> + Send,
        mut send: impl FnMut(TableSnapshotPage) -> F + Send,
    ) -> Result<bool> {
        if object.kind != ObjectKind::Table {
            return Err(snapshot_unsupported(
                "Whole-table export requires a base table",
            ));
        }
        let mut stop = std::pin::pin!(stop);
        let _execution = tokio::select! {
            biased;
            () = stop.as_mut() => return Ok(false),
            result = tokio::time::timeout(Duration::from_secs(5), self.execution.lock()) => {
                result.map_err(|_| Error::failed_precondition(
                    ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                    "Finish the current operation on this session before exporting the table",
                ))?
            }
        };
        if lock_transactions(&self.transaction).is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "End the existing transaction before exporting the table",
            ));
        }
        let provider = self.table_data_provider()?;
        let mut snapshot = SnapshotLease {
            session: self.session.as_ref(),
            stop,
            deadline: Instant::now() + SNAPSHOT_LIMIT,
            settled: false,
            in_flight: false,
        };
        let setup = snapshot
            .native(self.session.begin_table_snapshot(object, &options))
            .await;
        let txn = match setup {
            Ok(txn) => txn,
            Err(error) => {
                // A replied setup error has already restored the session or retired its actor.
                snapshot.settled =
                    !snapshot.in_flight && error.code() != ErrorCode::TRANSACTION_FAILED;
                return if snapshot.settled {
                    terminal(Err(error))
                } else {
                    Err(snapshot.retire(error).await)
                };
            }
        };
        let result = self
            .read_snapshot_pages(
                provider,
                object,
                page,
                options,
                include_ddl,
                &mut snapshot,
                &mut send,
            )
            .await;
        if snapshot.in_flight {
            return match result {
                Err(error) => Err(snapshot.retire(error).await),
                Ok(_) => {
                    unreachable!("unsettled native snapshot operation did not return an error")
                }
            };
        }
        let rollback = tokio::time::timeout(
            CLEANUP_LIMIT,
            self.session.rollback_isolated_transaction(&txn),
        )
        .await
        .map_err(|_| snapshot_timeout())
        .and_then(|result| result);
        if let Err(error) = rollback {
            return Err(snapshot.retire(error).await);
        }
        snapshot.settled = true;
        terminal(result)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "snapshot inputs and the page consumer have separate lifetimes"
    )]
    async fn read_snapshot_pages<F: Future<Output = bool> + Send>(
        &self,
        provider: &dyn sqarvo_driver_api::TableDataProvider,
        object: &ObjectRef,
        page: PageRequest,
        mut options: BrowseOptions,
        include_ddl: bool,
        snapshot: &mut SnapshotLease<'_, impl Future<Output = ()> + Send>,
        send: &mut (impl FnMut(TableSnapshotPage) -> F + Send),
    ) -> Result<bool> {
        if !options.sort.is_empty() {
            let keys = snapshot.native(provider.primary_key(object)).await?;
            for key in keys.columns {
                if !options
                    .sort
                    .iter()
                    .any(|term| term.column.eq_ignore_ascii_case(&key.name))
                {
                    options.sort.push(SortKey {
                        column: key.name,
                        direction: SortDirection::Asc,
                    });
                }
            }
        }
        let mut ddl = if include_ddl {
            let read = MetadataRead::new(QueryId::new());
            let definition = snapshot
                .native(self.metadata_provider()?.native_table_ddl(object, &read))
                .await?;
            Some(
                definition
                    .ddl
                    .filter(|ddl| definition.complete && ddl.exact && !ddl.text.is_empty())
                    .ok_or_else(|| {
                        snapshot_unsupported("An exact native table definition is unavailable")
                    })?
                    .text,
            )
        } else {
            None
        };
        let mut offset = 0u64;
        loop {
            if Instant::now() >= snapshot.deadline {
                return Err(snapshot_timeout());
            }
            options.offset = Some(offset);
            let data = snapshot
                .native(provider.browse(object, &page, &options))
                .await?;
            if !matches!(
                data.ordering,
                RowOrder::PrimaryKeyAscending | RowOrder::RequestedSort
            ) {
                return Err(Error::failed_precondition(
                    ErrorCode::TABLE_DATA_NO_PRIMARY_KEY,
                    "A one-page preview cannot be exported as a complete table",
                ));
            }
            let count = data.rows.len();
            let more = data.has_more;
            if count == 0 && more {
                return Err(Error::internal(
                    "The table snapshot returned an empty continuation page",
                ));
            }
            let accepted = tokio::select! {
                biased;
                () = snapshot.stop.as_mut() => return Ok(false),
                result = tokio::time::timeout_at(
                    snapshot.deadline.min(Instant::now() + CONSUMER_IDLE_LIMIT),
                    send(TableSnapshotPage { data, ddl: ddl.take() }),
                ) => result.map_err(|_| snapshot_timeout())?,
            };
            if !accepted || !more {
                return Ok(accepted);
            }
            offset = offset
                .checked_add(count as u64)
                .ok_or_else(|| Error::internal("The table snapshot offset overflowed"))?;
        }
    }
}

/// Armed until the driver confirms cleanup. Drop runs before the execution
/// lock is released, including if the producer task itself is aborted.
struct SnapshotLease<'a, F> {
    session: &'a dyn DriverSession,
    stop: Pin<&'a mut F>,
    deadline: Instant,
    settled: bool,
    in_flight: bool,
}

impl<F: Future<Output = ()>> SnapshotLease<'_, F> {
    async fn retire(&mut self, error: Error) -> Error {
        self.session.retire_table_snapshot();
        self.session.wait_table_snapshot_retired().await;
        self.settled = true;
        let cancelled = error.code() == ErrorCode::QUERY_CANCELLED;
        Error::new(
            ErrorCode::TABLE_SNAPSHOT_SESSION_RETIRED,
            if cancelled { ErrorCategory::Cancelled } else { ErrorCategory::FailedPrecondition },
            "The table snapshot ended and its database session was closed. Reconnect before retrying.",
        )
        .with_source(error)
    }

    async fn native<T>(&mut self, operation: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            () = self.stop.as_mut() => return Err(snapshot_cancelled()),
            () = std::future::ready(()) => {},
        }
        self.in_flight = true;
        let result = tokio::select! {
            biased;
            // Prefer a native acknowledgment that is already available.
            result = tokio::time::timeout_at(self.deadline.min(Instant::now() + NATIVE_LIMIT), operation)
                => result.map_err(|_| snapshot_timeout())?,
            () = self.stop.as_mut() => return Err(snapshot_cancelled()),
        };
        self.in_flight = false;
        result
    }
}

impl<F> Drop for SnapshotLease<'_, F> {
    fn drop(&mut self) {
        if !self.settled {
            self.session.retire_table_snapshot();
        }
    }
}

fn terminal(result: Result<bool>) -> Result<bool> {
    match result {
        Err(error) if error.code() == ErrorCode::QUERY_CANCELLED => Ok(false),
        other => other,
    }
}

fn snapshot_cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "The table snapshot was cancelled",
    )
}

fn snapshot_unsupported(message: &'static str) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, message)
}

fn snapshot_timeout() -> Error {
    Error::new(
        ErrorCode::from_static("table_data.snapshot_timeout"),
        ErrorCategory::Timeout,
        "The table snapshot exceeded its export deadline",
    )
}
