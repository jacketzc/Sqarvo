use mysql_async::{Conn, consts::StatusFlags, prelude::Queryable};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};

use crate::error::map_error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Engine {
    MariaDb,
    MySql,
}

impl Engine {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::MariaDb => "mariadb",
            Self::MySql => "mysql",
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::MariaDb => "MariaDB",
            Self::MySql => "MySQL",
        }
    }

    pub(crate) fn accepts(self, version: &str, release: (u16, u16, u16)) -> bool {
        let version = version.to_ascii_lowercase();
        match self {
            Self::MariaDb => version.contains("mariadb"),
            Self::MySql => !version.contains("mariadb") && matches!(release, (8, 0 | 4, _)),
        }
    }

    /// Used only on connections admitted by the driver's version check.
    pub(crate) fn on(conn: &Conn) -> Self {
        if conn.server_version().0 == 8 {
            Self::MySql
        } else {
            Self::MariaDb
        }
    }

    pub(crate) const fn server_id(self) -> &'static str {
        match self {
            Self::MariaDb => "@@GLOBAL.server_uid",
            Self::MySql => "@@GLOBAL.server_uuid",
        }
    }

    pub(crate) const fn transaction_read_only(self) -> &'static str {
        match self {
            Self::MariaDb => "@@SESSION.tx_read_only",
            Self::MySql => "@@SESSION.transaction_read_only",
        }
    }

    pub(crate) const fn generated(self) -> &'static str {
        match self {
            Self::MariaDb => "IS_GENERATED",
            Self::MySql => "IF(GENERATION_EXPRESSION <> '', 'ALWAYS', 'NEVER')",
        }
    }

    pub(crate) const fn innodb_tables(self) -> &'static str {
        match self {
            Self::MariaDb => "INNODB_SYS_TABLES",
            Self::MySql => "INNODB_TABLES",
        }
    }

    /// MySQL exposes the native transaction state in the protocol's status
    /// flags. A fresh `COM_PING` OK packet also works when the previous command
    /// failed or the session has no `InnoDB` transaction yet.
    pub(crate) async fn transaction_open(self, conn: &mut Conn) -> Result<bool> {
        let context = "Could not verify the database transaction state";
        match self {
            Self::MariaDb => conn
                .query_first("SELECT @@SESSION.in_transaction")
                .await
                .map_err(|error| map_error(error, context))?
                .ok_or_else(|| Error::failed_precondition(ErrorCode::TRANSACTION_FAILED, context)),
            Self::MySql => Ok(mysql_status(conn)
                .await?
                .contains(StatusFlags::SERVER_STATUS_IN_TRANS)),
        }
    }

    pub(crate) async fn idle_autocommit(self, conn: &mut Conn) -> Result<bool> {
        match self {
            Self::MariaDb => conn
                .query_first("SELECT @@SESSION.in_transaction, @@SESSION.autocommit")
                .await
                .map(|settings| settings == Some((false, true)))
                .map_err(|error| map_error(error, "Could not verify database autocommit")),
            Self::MySql => {
                let status = mysql_status(conn).await?;
                Ok(status.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT)
                    && !status.contains(StatusFlags::SERVER_STATUS_IN_TRANS))
            }
        }
    }
}

async fn mysql_status(conn: &mut Conn) -> Result<StatusFlags> {
    let context = "Could not verify the MySQL transaction state";
    conn.ping()
        .await
        .map_err(|error| map_error(error, context))?;
    conn.last_ok_packet()
        .map(mysql_async::OkPacket::status_flags)
        .ok_or_else(|| Error::failed_precondition(ErrorCode::TRANSACTION_FAILED, context))
}

/// MySQL has no SET STATEMENT wrapper for SHOW, DDL or DML. Bound the native
/// metadata-lock wait on this actor connection and restore the setting before
/// returning. Callers settle any command warnings inside the operation.
pub(crate) async fn with_mysql_lock_timeout<T>(
    conn: &mut Conn,
    seconds: u64,
    operation: impl AsyncFnOnce(&mut Conn) -> Result<T> + Send,
) -> Result<T> {
    if Engine::on(conn) == Engine::MariaDb {
        return operation(conn).await;
    }
    let map = |error| map_error(error, "Could not set the MySQL metadata lock timeout");
    let previous: u64 = conn
        .query_first("SELECT @@SESSION.lock_wait_timeout")
        .await
        .map_err(map)?
        .ok_or_else(|| Error::internal("MySQL did not report the metadata lock timeout"))?;
    if previous <= seconds {
        return operation(conn).await;
    }
    conn.exec_drop("SET SESSION lock_wait_timeout = ?", (seconds,))
        .await
        .map_err(map)?;
    let outcome = operation(conn).await;
    if !conn.is_disconnected()
        && !outcome
            .as_ref()
            .is_err_and(|error| error.category() == ErrorCategory::Unavailable)
    {
        conn.exec_drop("SET SESSION lock_wait_timeout = ?", (previous,))
            .await
            .map_err(map)?;
    }
    outcome
}

/// Administrative catalogs can be inspected. Managed data and structure
/// operations must not dispatch writes against their implementation tables.
pub(crate) fn reserved_catalog(catalog: &str) -> bool {
    matches!(
        catalog.to_ascii_lowercase().as_str(),
        "information_schema" | "mysql" | "performance_schema" | "sys" | "sqarvo_guard"
    )
}
