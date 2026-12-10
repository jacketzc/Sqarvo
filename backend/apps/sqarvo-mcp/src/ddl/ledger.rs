//! Cross-process execution slot and durable replay protection.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ring::hmac;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::Secret;
use sqarvo_local_store::credentials::{CredentialStore, MCP_DDL_KEY_REFERENCE};
use sqarvo_local_store::file_lock::{LockMode, try_lock};
use uuid::Uuid;

const TTL: i64 = 86_400;
const FUTURE_SKEW: i64 = 60;
const MAX_RECORDS: u32 = 4096;
const LEDGER_VERSION: i64 = 2;
const LEGACY_KEY: i64 = 0;
const SCOPED_KEY: i64 = 1;
const LEGACY_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS operations (
        id TEXT PRIMARY KEY, stamp INTEGER NOT NULL,
        digest BLOB NOT NULL, target TEXT NOT NULL,
        response TEXT, unresolved INTEGER NOT NULL CHECK (unresolved IN (0,1))
    );
    CREATE TABLE IF NOT EXISTS clock (last_seen INTEGER NOT NULL);
    INSERT INTO clock SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM clock);";

struct KeyStores<'a> {
    current: &'a dyn CredentialStore,
    read_legacy: &'a dyn Fn() -> Result<Secret>,
    legacy_shares_current: bool,
}

impl KeyStores<'_> {
    fn verify_replay(
        &self,
        key_scope: i64,
        canonical: &[u8],
        digest: &[u8],
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let secret = match key_scope {
            LEGACY_KEY => (self.read_legacy)()?,
            SCOPED_KEY => self.current.get(MCP_DDL_KEY_REFERENCE)?,
            _ => return Err(storage()),
        };
        check()?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.expose().as_bytes());
        hmac::verify(&key, canonical, digest).map_err(|_| {
            Error::failed_precondition(
                ErrorCode::MCP_DDL_OPERATION_CONFLICT,
                "operation_id has already been used for another schema change",
            )
        })
    }
}

fn read_legacy_key(store: &dyn CredentialStore, legacy_shares_current: bool) -> Result<Secret> {
    #[cfg(windows)]
    if !legacy_shares_current {
        return sqarvo_local_store::credentials::read_legacy_mcp_ddl_key();
    }
    #[cfg(not(windows))]
    let _ = legacy_shares_current;

    store.get(MCP_DDL_KEY_REFERENCE)
}

pub(super) fn has_unresolved(directory: &Path) -> Result<bool> {
    let path = directory.join("ddl-state.sqlite3");
    if !path.try_exists().map_err(|_| storage())? {
        return Ok(false);
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| storage())?;
    db.busy_timeout(std::time::Duration::from_millis(250))
        .map_err(|_| storage())?;
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE unresolved = 1)",
        [],
        |row| row.get(0),
    )
    .map_err(|_| storage())
}

pub(super) struct Slot {
    _lock: File,
    path: PathBuf,
}

pub(super) enum Reservation {
    New,
    Existing(Value),
}

impl Slot {
    pub(super) fn acquire(directory: &Path) -> Result<Self> {
        let lock = private_file(&directory.join("ddl.lock"))?;
        if !try_lock(&lock, LockMode::Exclusive).map_err(|_| storage())? {
            return Err(Error::failed_precondition(
                ErrorCode::MCP_DDL_BUSY,
                "A schema change is already running",
            ));
        }
        Ok(Self {
            _lock: lock,
            path: directory.join("ddl-state.sqlite3"),
        })
    }

    fn open(&self) -> Result<Connection> {
        private_file(&self.path)?;
        let db = Connection::open(&self.path).map_err(|_| storage())?;
        db.execute_batch(
            "PRAGMA journal_mode=DELETE;
             PRAGMA synchronous=EXTRA;",
        )
        .map_err(|_| storage())?;
        match ledger_version(&db)? {
            0 => db.execute_batch(LEGACY_SCHEMA).map_err(|_| storage())?,
            1 | LEDGER_VERSION => {}
            _ => return Err(storage()),
        }
        Ok(db)
    }

    pub(super) fn reserve(
        directory: &Path,
        id: Uuid,
        canonical: &[u8],
        target: &Value,
        open_store: impl FnOnce() -> Arc<dyn CredentialStore>,
        injected: bool,
        check: impl Fn() -> Result<()>,
    ) -> Result<(Self, Reservation)> {
        check()?;
        let store = open_store();
        check()?;
        let slot = Self::acquire(directory)?;
        // Only the Windows system store has a distinct raw target for legacy records.
        let legacy_shares_current = !cfg!(windows) || injected;
        let reservation = slot.reserve_with(
            id,
            canonical,
            target,
            &KeyStores {
                current: store.as_ref(),
                read_legacy: &|| read_legacy_key(store.as_ref(), legacy_shares_current),
                legacy_shares_current,
            },
            time::OffsetDateTime::now_utc().unix_timestamp(),
            check,
        )?;
        Ok((slot, reservation))
    }

    fn reserve_with(
        &self,
        id: Uuid,
        canonical: &[u8],
        target: &Value,
        keys: &KeyStores<'_>,
        now: i64,
        check: impl Fn() -> Result<()>,
    ) -> Result<Reservation> {
        let stamp = id
            .get_timestamp()
            .and_then(|timestamp| i64::try_from(timestamp.to_unix().0).ok())
            .ok_or_else(storage)?;
        let mut db = self.open()?;
        let tx = db.transaction().map_err(|_| storage())?;
        let last: i64 = tx
            .query_row("SELECT last_seen FROM clock", [], |row| row.get(0))
            .map_err(|_| storage())?;
        if now < last || stamp < now - TTL || stamp > now + FUTURE_SKEW {
            return Err(Error::invalid_argument(
                ErrorCode::MCP_INVALID_ARGUMENT,
                "operation_id expired, is dated in the future, or the system clock moved backward",
            ));
        }
        check()?;
        // Only a new reservation commits the schema upgrade.
        upgrade(&tx)?;
        let id = id.to_string();
        let existing = tx
            .query_row(
                "SELECT digest, response, key_scope FROM operations_v2 WHERE id = ?",
                [&id],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| storage())?;
        check()?;
        if let Some((old_digest, response, key_scope)) = existing {
            keys.verify_replay(key_scope, canonical, &old_digest, &check)?;
            return Ok(Reservation::Existing(match response {
                Some(response) => serde_json::from_str(&response).map_err(|_| storage())?,
                None => unknown(&id, target),
            }));
        }
        let unresolved: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM operations_v2 WHERE unresolved = 1)",
                [],
                |row| row.get(0),
            )
            .map_err(|_| storage())?;
        if unresolved {
            return Err(Error::failed_precondition(
                ErrorCode::MCP_DDL_UNRESOLVED,
                "Execution is paused pending verification of a schema change",
            ));
        }
        let current_key_in_use: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM operations_v2 WHERE key_scope = ? OR ?)",
                params![SCOPED_KEY, keys.legacy_shares_current],
                |row| row.get(0),
            )
            .map_err(|_| storage())?;
        tx.execute("UPDATE clock SET last_seen = ?", [now])
            .map_err(|_| storage())?;
        tx.execute(
            "DELETE FROM operations_v2 WHERE unresolved = 0 AND stamp < ?",
            [now - TTL],
        )
        .map_err(|_| storage())?;
        let retained: u32 = tx
            .query_row("SELECT count(*) FROM operations_v2", [], |row| row.get(0))
            .map_err(|_| storage())?;
        if retained >= MAX_RECORDS {
            return Err(Error::resource_exhausted(
                ErrorCode::MCP_DDL_LEDGER_FULL,
                "The schema change log is full",
            ));
        }
        check()?;
        let secret = scoped_key(keys.current, current_key_in_use, &check)?;
        check()?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.expose().as_bytes());
        let digest = hmac::sign(&key, canonical);
        tx.execute(
            "INSERT INTO operations_v2 (id, stamp, digest, target, response, unresolved, key_scope)
             VALUES (?, ?, ?, ?, NULL, 1, ?)",
            params![id, stamp, digest.as_ref(), target.to_string(), SCOPED_KEY],
        )
        .map_err(|_| storage())?;
        check()?;
        tx.commit().map_err(|_| storage())?;
        Ok(Reservation::New)
    }

    pub(super) fn unresolved(&self, id: Uuid) -> Result<(Value, Value)> {
        let db = self.open()?;
        let key = id.to_string();
        let (target, response): (String, Option<String>) = db
            .query_row(
                "SELECT target, response FROM operations WHERE id = ? AND unresolved = 1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|_| storage())?
            .ok_or_else(|| {
                Error::not_found(
                    ErrorCode::MCP_DDL_UNRESOLVED,
                    "This operation has no pending barrier",
                )
            })?;
        let target = serde_json::from_str(&target).map_err(|_| storage())?;
        let response = response.map_or_else(
            || Ok(unknown(&key, &target)),
            |response| serde_json::from_str(&response).map_err(|_| storage()),
        )?;
        Ok((target, response))
    }

    pub(super) fn finish(&self, id: Uuid, response: &Value, unresolved: bool) -> Result<()> {
        let db = self.open()?;
        let table = match ledger_version(&db)? {
            0 | 1 => "operations",
            LEDGER_VERSION => "operations_v2",
            _ => return Err(storage()),
        };
        let changed = db
            .execute(
                &format!(
                    "UPDATE {table} SET response = ?, unresolved = ? WHERE id = ? AND unresolved = 1"
                ),
                params![response.to_string(), unresolved, id.to_string()],
            )
            .map_err(|_| storage())?;
        if changed != 1 {
            return Err(storage());
        }
        Ok(())
    }
}

fn ledger_version(db: &Connection) -> Result<i64> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| storage())
}

fn upgrade(tx: &Transaction<'_>) -> Result<()> {
    let previous_key_scope = match ledger_version(tx)? {
        LEDGER_VERSION => return Ok(()),
        0 => LEGACY_KEY,
        1 => SCOPED_KEY,
        _ => return Err(storage()),
    };
    // Older binaries can inspect and report barriers through the original relation.
    // Their writes fail because SQLite views are read-only unless given write triggers.
    tx.execute_batch(&format!(
        "ALTER TABLE operations RENAME TO operations_v2;
         ALTER TABLE operations_v2 ADD COLUMN key_scope INTEGER NOT NULL DEFAULT {previous_key_scope}
            CHECK (key_scope IN ({LEGACY_KEY}, {SCOPED_KEY}));
         CREATE VIEW operations AS SELECT id, stamp, digest, target, response, unresolved
            FROM operations_v2;"
    ))
    .map_err(|_| storage())?;
    tx.pragma_update(None, "user_version", LEDGER_VERSION)
        .map_err(|_| storage())
}

fn scoped_key(
    store: &dyn CredentialStore,
    current_key_in_use: bool,
    check: impl Fn() -> Result<()>,
) -> Result<Secret> {
    match store.get(MCP_DDL_KEY_REFERENCE) {
        Ok(secret) => Ok(secret),
        Err(error) if error.code() == ErrorCode::CREDENTIAL_NOT_FOUND && !current_key_in_use => {
            check()?;
            let mut random = [0_u8; 32];
            getrandom::fill(&mut random).map_err(|_| storage())?;
            let mut encoded = String::with_capacity(64);
            for byte in random {
                write!(&mut encoded, "{byte:02x}").map_err(|_| storage())?;
            }
            let secret = Secret::new(encoded);
            store.set(MCP_DDL_KEY_REFERENCE, &secret)?;
            Ok(secret)
        }
        Err(error) => Err(error),
    }
}

fn unknown(id: &str, target: &Value) -> Value {
    serde_json::json!({
        "operation_id": id, "target": target, "state": "outcome_unknown", "effect": "unknown",
        "error": {
            "code": "mcp.ddl_outcome_unknown", "category": "failed_precondition",
            "message": "The schema change operation has no persisted final state. Check the database and audit log", "retryable": false
        }
    })
}

fn private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|_| storage())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| storage())?;
    }
    Ok(file)
}

fn storage() -> Error {
    Error::internal("Could not verify the persisted DDL execution state")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_local_store::{MemoryCredentialStore, UnavailableCredentialStore};

    const NOW: i64 = 1_800_000_000;

    fn operation_id(timestamp: i64, sequence: u8) -> Uuid {
        let millis = u64::try_from(timestamp).unwrap() * 1000;
        let mut bytes = [0; 16];
        bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
        bytes[6] = 0x70;
        bytes[8] = 0x80;
        bytes[15] = sequence;
        Uuid::from_bytes(bytes)
    }

    fn old_schema(db: &Connection, version: i64) {
        db.execute_batch(LEGACY_SCHEMA).unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
    }

    fn insert_old_record(db: &Connection, id: Uuid, secret: &[u8], unresolved: bool) {
        let digest = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), b"original plan");
        db.execute(
            "INSERT INTO operations VALUES (?, ?, ?, '{}', NULL, ?)",
            params![id.to_string(), NOW, digest.as_ref(), unresolved],
        )
        .unwrap();
    }

    #[test]
    fn crashed_reservation_blocks_different_ids_and_retains_unknown_status() {
        let base = tempfile::tempdir().unwrap();
        let keyring = MemoryCredentialStore::new();
        let keys = KeyStores {
            current: &keyring,
            read_legacy: &|| panic!("a scoped ledger must not read a legacy credential"),
            legacy_shares_current: false,
        };
        let target = serde_json::json!({"table":"fixture"});
        let now = NOW;
        let operation = operation_id(now, 1);
        let slot = Slot::acquire(base.path()).unwrap();
        assert!(matches!(
            slot.reserve_with(operation, b"plan", &target, &keys, now, || Ok(())),
            Ok(Reservation::New)
        ));
        assert!(has_unresolved(base.path()).unwrap());
        assert_eq!(
            Slot::acquire(base.path()).err().unwrap().code(),
            ErrorCode::MCP_DDL_BUSY
        );
        drop(slot);
        let slot = Slot::acquire(base.path()).unwrap();
        let replay = slot
            .reserve_with(operation, b"plan", &target, &keys, now, || Ok(()))
            .unwrap();
        assert!(
            matches!(replay, Reservation::Existing(value) if value["state"] == "outcome_unknown")
        );
        assert_eq!(
            slot.reserve_with(operation, b"different", &target, &keys, now, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::MCP_DDL_OPERATION_CONFLICT
        );
        assert_eq!(
            slot.reserve_with(
                operation_id(now, 2),
                b"plan",
                &target,
                &keys,
                now,
                || Ok(())
            )
            .err()
            .unwrap()
            .code(),
            ErrorCode::MCP_DDL_UNRESOLVED
        );
        let (_, response) = slot.unresolved(operation).unwrap();
        slot.finish(operation, &response, false).unwrap();
        assert!(!has_unresolved(base.path()).unwrap());
        assert!(
            matches!(slot.reserve_with(operation, b"plan", &target, &keys, now, || Ok(())),
            Ok(Reservation::Existing(value)) if value["state"] == "outcome_unknown")
        );
        assert!(keyring.contains(MCP_DDL_KEY_REFERENCE));
        keyring.delete(MCP_DDL_KEY_REFERENCE).unwrap();
        assert_eq!(
            slot.reserve_with(operation, b"plan", &target, &keys, now, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::CREDENTIAL_NOT_FOUND
        );
        assert!(
            keyring.is_empty(),
            "a missing committed key must not be replaced"
        );
        assert_eq!(
            slot.reserve_with(
                operation_id(now, 2),
                b"new plan",
                &target,
                &keys,
                now,
                || Ok(())
            )
            .err()
            .unwrap()
            .code(),
            ErrorCode::CREDENTIAL_NOT_FOUND
        );
        assert!(keyring.is_empty());
    }

    #[test]
    fn only_a_legacy_replay_reads_the_legacy_key() {
        let base = tempfile::tempdir().unwrap();
        let slot = Slot::acquire(base.path()).unwrap();
        let target = serde_json::json!({});
        let operation = operation_id(NOW, 1);
        let db = Connection::open(&slot.path).unwrap();
        old_schema(&db, 0);
        insert_old_record(&db, operation, b"synthetic legacy key", true);
        let legacy = MemoryCredentialStore::new();
        legacy
            .set(MCP_DDL_KEY_REFERENCE, &Secret::new("synthetic legacy key"))
            .unwrap();
        let scoped = MemoryCredentialStore::new();
        let read_legacy = || legacy.get(MCP_DDL_KEY_REFERENCE);
        let keys = KeyStores {
            current: &scoped,
            read_legacy: &read_legacy,
            legacy_shares_current: false,
        };
        let scoped_only = KeyStores {
            current: &scoped,
            read_legacy: &|| panic!("only legacy replay may read the legacy target"),
            legacy_shares_current: false,
        };

        assert!(matches!(
            slot.reserve_with(operation, b"original plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::Existing(value)) if value["state"] == "outcome_unknown"
        ));
        let next = operation_id(NOW, 2);
        assert_eq!(
            slot.reserve_with(next, b"next plan", &target, &scoped_only, NOW, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::MCP_DDL_UNRESOLVED
        );
        assert!(scoped.is_empty());
        let (_, response) = slot.unresolved(operation).unwrap();
        slot.finish(operation, &response, false).unwrap();
        legacy
            .set(
                MCP_DDL_KEY_REFERENCE,
                &Secret::new("synthetic replacement password"),
            )
            .unwrap();
        assert_eq!(
            slot.reserve_with(operation, b"original plan", &target, &keys, NOW, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::MCP_DDL_OPERATION_CONFLICT
        );
        assert!(matches!(
            slot.reserve_with(next, b"next plan", &target, &scoped_only, NOW, || Ok(())),
            Ok(Reservation::New)
        ));
        let provenance: Vec<i64> = db
            .prepare("SELECT key_scope FROM operations_v2 ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(provenance, [LEGACY_KEY, SCOPED_KEY]);
        assert!(
            read_legacy()
                .unwrap()
                .expose()
                .eq("synthetic replacement password")
        );
        legacy.delete(MCP_DDL_KEY_REFERENCE).unwrap();
        assert!(matches!(
            slot.reserve_with(next, b"next plan", &target, &scoped_only, NOW, || Ok(())),
            Ok(Reservation::Existing(value)) if value["state"] == "outcome_unknown"
        ));
        assert_eq!(
            slot.reserve_with(operation, b"original plan", &target, &keys, NOW, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::CREDENTIAL_NOT_FOUND
        );
        assert!(legacy.is_empty());
        assert!(has_unresolved(base.path()).unwrap());
    }

    #[test]
    fn previous_scoped_ledger_is_readable_and_old_sql_cannot_write_through_the_view() {
        let base = tempfile::tempdir().unwrap();
        let slot = Slot::acquire(base.path()).unwrap();
        let db = Connection::open(&slot.path).unwrap();
        old_schema(&db, 1);
        let operation = operation_id(NOW, 1);
        insert_old_record(&db, operation, b"synthetic scoped key", true);
        let scoped = MemoryCredentialStore::new();
        scoped
            .set(MCP_DDL_KEY_REFERENCE, &Secret::new("synthetic scoped key"))
            .unwrap();
        let keys = KeyStores {
            current: &scoped,
            read_legacy: &|| panic!("previous scoped rows must never read the legacy target"),
            legacy_shares_current: false,
        };
        let target = serde_json::json!({});
        assert!(matches!(
            slot.reserve_with(operation, b"original plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::Existing(value)) if value["state"] == "outcome_unknown"
        ));
        assert_eq!(ledger_version(&db).unwrap(), 1);
        let (_, response) = slot.unresolved(operation).unwrap();
        slot.finish(operation, &response, false).unwrap();
        assert_eq!(ledger_version(&db).unwrap(), 1);
        let next = operation_id(NOW, 2);
        assert!(matches!(
            slot.reserve_with(next, b"next plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::New)
        ));
        assert_eq!(ledger_version(&db).unwrap(), LEDGER_VERSION);

        // The old binary still initializes and reads the original relation.
        db.execute_batch(LEGACY_SCHEMA).unwrap();
        let old_id: String = db
            .query_row(
                "SELECT id FROM operations WHERE unresolved = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(old_id, next.to_string());
        for sql in [
            "INSERT INTO operations VALUES ('new', 1, X'00', '{}', NULL, 1)",
            "DELETE FROM operations WHERE unresolved = 0 AND stamp < 2",
            "UPDATE operations SET response = '{}', unresolved = 0 WHERE unresolved = 1",
        ] {
            assert!(
                db.execute(sql, [])
                    .unwrap_err()
                    .to_string()
                    .contains("it is a view")
            );
        }
        {
            let old_transaction = db.unchecked_transaction().unwrap();
            old_transaction
                .execute("UPDATE clock SET last_seen = ?", [NOW + 1])
                .unwrap();
            old_transaction
                .execute(
                    "DELETE FROM operations WHERE unresolved = 0 AND stamp < ?",
                    [NOW - TTL],
                )
                .unwrap_err();
        }
        let last: i64 = db
            .query_row("SELECT last_seen FROM clock", [], |row| row.get(0))
            .unwrap();
        assert_eq!(last, NOW);
        assert!(has_unresolved(base.path()).unwrap());
    }

    #[test]
    fn aborted_probe_leaves_the_cross_process_slot_available() {
        let base = tempfile::tempdir().unwrap();
        let probed = std::cell::Cell::new(false);
        let mut peer_slot = None;
        let result = Slot::reserve(
            base.path(),
            operation_id(NOW, 1),
            b"plan",
            &serde_json::json!({}),
            || {
                peer_slot = Some(Slot::acquire(base.path()).unwrap());
                probed.set(true);
                Arc::new(MemoryCredentialStore::new())
            },
            true,
            || {
                if probed.get() {
                    Err(Error::new(
                        ErrorCode::QUERY_CANCELLED,
                        sqarvo_common::ErrorCategory::Cancelled,
                        "synthetic probe cancellation",
                    ))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result.err().unwrap().code(), ErrorCode::QUERY_CANCELLED);
        assert!(peer_slot.is_some());
        assert!(!base.path().join("ddl-state.sqlite3").exists());
    }

    #[test]
    fn new_ledger_store_errors_do_not_fall_back() {
        let base = tempfile::tempdir().unwrap();
        let slot = Slot::acquire(base.path()).unwrap();
        let keys = KeyStores {
            current: &UnavailableCredentialStore,
            read_legacy: &|| panic!("an empty ledger must not read a legacy credential"),
            legacy_shares_current: false,
        };
        assert_eq!(
            slot.reserve_with(
                operation_id(NOW, 1),
                b"plan",
                &serde_json::json!({}),
                &keys,
                NOW,
                || Ok(()),
            )
            .err()
            .unwrap()
            .code(),
            ErrorCode::CREDENTIAL_UNAVAILABLE
        );
        assert!(!has_unresolved(base.path()).unwrap());
    }

    #[test]
    fn shared_key_cannot_be_recreated_while_legacy_rows_depend_on_it() {
        let base = tempfile::tempdir().unwrap();
        let slot = Slot::acquire(base.path()).unwrap();
        let db = Connection::open(&slot.path).unwrap();
        old_schema(&db, 0);
        let legacy = operation_id(NOW, 1);
        insert_old_record(&db, legacy, b"synthetic shared key", false);

        let shared = MemoryCredentialStore::new();
        let keys = KeyStores {
            current: &shared,
            read_legacy: &|| read_legacy_key(&shared, true),
            legacy_shares_current: true,
        };
        let target = serde_json::json!({});
        let next = operation_id(NOW, 2);
        assert_eq!(
            slot.reserve_with(next, b"next plan", &target, &keys, NOW, || Ok(()))
                .err()
                .unwrap()
                .code(),
            ErrorCode::CREDENTIAL_NOT_FOUND
        );
        assert!(shared.is_empty());
        assert_eq!(ledger_version(&db).unwrap(), 0);

        shared
            .set(MCP_DDL_KEY_REFERENCE, &Secret::new("synthetic shared key"))
            .unwrap();
        assert!(matches!(
            slot.reserve_with(next, b"next plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::New)
        ));
        assert!(matches!(
            slot.reserve_with(legacy, b"original plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::Existing(_))
        ));
    }

    #[test]
    fn rejected_reservations_leave_old_ledgers_writable() {
        for version in [0, 1] {
            let base = tempfile::tempdir().unwrap();
            let slot = Slot::acquire(base.path()).unwrap();
            let db = Connection::open(&slot.path).unwrap();
            old_schema(&db, version);
            insert_old_record(&db, operation_id(NOW, 1), b"synthetic key", false);

            let keys = KeyStores {
                current: &UnavailableCredentialStore,
                read_legacy: &|| panic!("a rejected reservation must not read a legacy key"),
                legacy_shares_current: false,
            };
            let target = serde_json::json!({});
            for (id, code) in [
                (
                    operation_id(NOW - TTL - 1, 2),
                    ErrorCode::MCP_INVALID_ARGUMENT,
                ),
                (operation_id(NOW, 2), ErrorCode::CREDENTIAL_UNAVAILABLE),
            ] {
                assert_eq!(
                    slot.reserve_with(id, b"next plan", &target, &keys, NOW, || Ok(()))
                        .err()
                        .unwrap()
                        .code(),
                    code
                );
                assert_eq!(ledger_version(&db).unwrap(), version);
            }
            let last: i64 = db
                .query_row("SELECT last_seen FROM clock", [], |row| row.get(0))
                .unwrap();
            assert_eq!(last, 0);
            insert_old_record(&db, operation_id(NOW, 2), b"synthetic key", false);
        }
    }

    #[test]
    fn canceled_first_reservation_keeps_the_scoped_key_for_retry() {
        let base = tempfile::tempdir().unwrap();
        let slot = Slot::acquire(base.path()).unwrap();
        let scoped = MemoryCredentialStore::new();
        let keys = KeyStores {
            current: &scoped,
            read_legacy: &|| panic!("a new ledger must not read a legacy credential"),
            legacy_shares_current: false,
        };
        let operation = operation_id(NOW, 1);
        let target = serde_json::json!({});
        let interrupted = slot.reserve_with(operation, b"plan", &target, &keys, NOW, || {
            // Interrupt after the first key write, before committing the reservation.
            if scoped.contains(MCP_DDL_KEY_REFERENCE) {
                Err(Error::internal("synthetic interruption"))
            } else {
                Ok(())
            }
        });
        assert!(interrupted.is_err());
        assert!(!has_unresolved(base.path()).unwrap());
        let db = Connection::open(&slot.path).unwrap();
        assert_eq!(ledger_version(&db).unwrap(), 0);
        let key = scoped.get(MCP_DDL_KEY_REFERENCE).unwrap();
        assert!(matches!(
            slot.reserve_with(operation, b"plan", &target, &keys, NOW, || Ok(())),
            Ok(Reservation::New)
        ));
        assert_eq!(ledger_version(&db).unwrap(), LEDGER_VERSION);
        assert!(
            scoped
                .get(MCP_DDL_KEY_REFERENCE)
                .unwrap()
                .expose()
                .eq(key.expose())
        );
    }
}
