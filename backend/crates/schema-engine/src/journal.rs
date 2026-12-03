//! Private durable GUI intent journal and cross-process ownership.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_local_store::file_lock::{LockMode, try_lock};
use uuid::Uuid;

use crate::{MAX_UNSETTLED, Operation, OperationState, blocked, limit};

#[derive(Clone)]
pub(crate) struct Journal {
    directory: PathBuf,
}

impl Journal {
    pub(crate) fn new(data: &Path) -> Self {
        Self {
            directory: data.join("schema"),
        }
    }

    fn database(&self) -> Result<Connection> {
        self.ensure_dir()?;
        let conn =
            Connection::open(self.directory.join("operations.sqlite")).map_err(unavailable)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(unavailable)?;
        conn.execute_batch(
            "PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS operation (
                 serial INTEGER PRIMARY KEY,
                 id TEXT UNIQUE NOT NULL,
                 driver TEXT NOT NULL,
                 unsettled INTEGER NOT NULL,
                 body TEXT NOT NULL
             );",
        )
        .map_err(unavailable)?;
        Ok(conn)
    }

    fn ensure_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.directory).map_err(unavailable)?;
        sqarvo_local_store::restrict_to_owner(&self.directory).map_err(unavailable)
    }

    /// Lock names contain only validated driver identifiers.
    fn lock(&self, driver: &str) -> Result<Option<File>> {
        if driver.is_empty()
            || !driver
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(blocked("The structure driver cannot be locked safely"));
        }
        self.ensure_dir()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join(format!("{driver}.lock")))
            .map_err(unavailable)?;
        let locked = try_lock(&file, LockMode::Exclusive).map_err(unavailable)?;
        Ok(locked.then_some(file))
    }

    pub(crate) async fn ownership(&self, driver: String) -> Result<File> {
        let journal = self.clone();
        blocking(move || journal.lock(&driver))
            .await?
            .ok_or_else(|| {
                blocked("A structure operation or recovery is already running for this driver")
            })
    }

    pub(crate) async fn reserve(&self, operation: Operation) -> Result<()> {
        let journal = self.clone();
        blocking(move || {
            let mut conn = journal.database()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(unavailable)?;
            let pending: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM operation WHERE unsettled=1",
                    [],
                    |r| r.get(0),
                )
                .map_err(unavailable)?;
            if pending >= MAX_UNSETTLED {
                return Err(limit());
            }
            let contested: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM operation WHERE driver=?1 AND unsettled=1)",
                    [&operation.driver],
                    |r| r.get(0),
                )
                .map_err(unavailable)?;
            if contested {
                return Err(Error::failed_precondition(
                    ErrorCode::SCHEMA_UNSETTLED,
                    "Resolve the previous structure operation before writing",
                ));
            }
            tx.execute(
                "INSERT INTO operation(id,driver,unsettled,body) VALUES(?1,?2,1,?3)",
                params![
                    operation.id.to_string(),
                    operation.driver,
                    encode(&operation)?
                ],
            )
            .map_err(unavailable)?;
            tx.commit().map_err(unavailable)
        })
        .await
    }

    pub(crate) async fn store(&self, operation: Operation) -> Result<()> {
        let journal = self.clone();
        blocking(move || {
            let mut conn = journal.database()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(unavailable)?;
            let count = tx.execute("UPDATE operation SET unsettled=?2, body=?3 WHERE id=?1",
                params![operation.id.to_string(), operation.unsettled(), encode(&operation)?]).map_err(unavailable)?;
            if count != 1 {
                return Err(blocked("The durable structure record could not be updated"));
            }
            if !operation.unsettled() {
                tx.execute("DELETE FROM operation WHERE unsettled=0 AND serial NOT IN
                    (SELECT serial FROM operation WHERE unsettled=0 ORDER BY serial DESC LIMIT 256)", []).map_err(unavailable)?;
            }
            tx.commit().map_err(unavailable)
        }).await
    }

    pub(crate) async fn get(&self, id: Uuid) -> Result<Option<Operation>> {
        let journal = self.clone();
        blocking(move || {
            let conn = journal.database()?;
            let body: Option<String> = conn
                .query_row(
                    "SELECT body FROM operation WHERE id=?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(unavailable)?;
            body.map(decode).transpose()
        })
        .await
    }

    pub(crate) async fn pending(&self, driver: String) -> Result<Vec<Operation>> {
        let journal = self.clone();
        blocking(move || {
            let conn = journal.database()?;
            let mut statement = conn
                .prepare(
                    "SELECT body FROM operation WHERE unsettled=1 AND driver=?1 ORDER BY serial",
                )
                .map_err(unavailable)?;
            let rows = statement
                .query_map([driver], |row| row.get::<_, String>(0))
                .map_err(unavailable)?;
            rows.map(|row| decode(row.map_err(unavailable)?)).collect()
        })
        .await
    }

    /// If no process owns the driver, a running record can only be a lost receipt.
    pub(crate) async fn observe(&self, mut record: Operation) -> Result<Operation> {
        if record.state != OperationState::Running {
            return Ok(record);
        }
        let journal = self.clone();
        blocking(move || {
            if let Some(_ownership) = journal.lock(&record.driver)? {
                // A writer may have finished between reading the record and acquiring ownership.
                let conn = journal.database()?;
                record = decode(
                    conn.query_row(
                        "SELECT body FROM operation WHERE id=?1",
                        [record.id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(unavailable)?,
                )?;
                if record.state == OperationState::Running {
                    record.state = OperationState::Unknown;
                }
            }
            Ok(record)
        })
        .await
    }
}

fn encode(operation: &Operation) -> Result<String> {
    serde_json::to_string(operation).map_err(unavailable)
}

#[allow(clippy::needless_pass_by_value)]
fn decode(body: String) -> Result<Operation> {
    serde_json::from_str(&body).map_err(unavailable)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(unavailable)?
}

#[allow(clippy::needless_pass_by_value)]
fn unavailable<E>(_error: E) -> Error {
    Error::new(
        ErrorCode::SCHEMA_BLOCKED,
        sqarvo_common::ErrorCategory::Unavailable,
        "The private structure operation journal is unavailable",
    )
}
