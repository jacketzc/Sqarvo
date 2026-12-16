//! Match Windows VFS handles and exclude local aliases during Empty Table.
//! Reservations cover this process's SQLite actors only. Other processes rely
//! on SQLite's own VFS locks and must use the same filesystem and WAL paths.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_void};
use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, ffi};

// Win32 FILE_ID_INFO and FILE_INFO_BY_HANDLE_CLASS::FileIdInfo.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(C)]
struct FileIdInfo {
    volume_serial_number: u64,
    file_id: [u8; 16],
}

const FILE_ID_INFO: i32 = 18;
const FILE_STANDARD_INFO: i32 = 1;

#[derive(Default)]
#[repr(C)]
struct FileStandardInfo {
    allocation_size: i64,
    end_of_file: i64,
    number_of_links: u32,
    delete_pending: u8,
    directory: u8,
}

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_SHARE_READ_WRITE: u32 = 0x3;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

// The bundled implementation maps win32 and win32-longpath to winIoMethod,
// which supplies both Win32 byte-range locks and WAL shared-memory locks.
const LOCKING_VFS_SOURCE: &CStr =
    c"2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76";

#[allow(unsafe_code)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        file: *mut c_void,
        class: i32,
        info: *mut c_void,
        size: u32,
    ) -> i32;
}

// Both callers keep the owner of the handle alive through this metadata query.
fn file_id(handle: *mut c_void) -> Option<FileIdInfo> {
    if handle.is_null() || handle == (-1_isize) as *mut c_void {
        return None;
    }
    let mut info = FileIdInfo::default();
    let size = u32::try_from(size_of::<FileIdInfo>()).ok()?;
    // SAFETY: The handle is borrowed from a live owner and the output buffer
    // has the layout and size required by the Win32 FileIdInfo class.
    #[allow(unsafe_code)]
    let ok = unsafe {
        GetFileInformationByHandleEx(handle, FILE_ID_INFO, ptr::from_mut(&mut info).cast(), size)
    };
    (ok != 0 && info.file_id != [0; 16]).then_some(info)
}

pub(super) fn main_write_transaction(connection: &Connection) -> bool {
    // SAFETY: SQLite owns the handle for the lifetime of the borrowed connection.
    #[allow(unsafe_code)]
    let state = unsafe { ffi::sqlite3_txn_state(connection.handle(), c"main".as_ptr()) };
    state == ffi::SQLITE_TXN_WRITE
}

pub(super) fn verified_domain(
    connection: &Connection,
    catalog: &str,
    path: &str,
) -> Option<String> {
    let (opened, _) = verified_file(connection, catalog, path)?;
    Some(format!(
        "sqlite:win32:{:016x}:{:032x}",
        opened.volume_serial_number,
        u128::from_be_bytes(opened.file_id)
    ))
}

// The main file ID still identifies editor conflicts across aliases. It cannot
// prove that two paths share the same -wal and -shm locks for a destructive write.
pub(super) fn verified_write_target(connection: &Connection) -> bool {
    let Some((_, file)) = connection
        .path()
        .and_then(|path| verified_file(connection, "main", path))
    else {
        return false;
    };
    let mut info = FileStandardInfo::default();
    let Ok(size) = u32::try_from(size_of::<FileStandardInfo>()) else {
        return false;
    };
    // SAFETY: The verified File owns this handle for the full call. The output
    // buffer matches the Win32 FILE_STANDARD_INFO layout and length.
    #[allow(unsafe_code)]
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO,
            ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    ok != 0 && info.number_of_links == 1 && info.delete_pending == 0 && info.directory == 0
}

// Unknown paths may have their own WAL even when the verified path has only
// one hard link. Register such sessions before publication and until the
// SQLite actor exits. Only the bookkeeping below holds the mutex, never SQL.
enum FileUse {
    Aliases(usize),
    Clearing,
}

// None is a file-backed alias whose identity is unavailable. It excludes
// destructive actions only. Independent known files never share a reservation.
type FileUses = BTreeMap<Option<FileIdInfo>, FileUse>;
static ACTIVE: Mutex<FileUses> = Mutex::new(BTreeMap::new());

pub(crate) struct Reservation(Option<FileIdInfo>);

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut uses = ACTIVE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match uses.get_mut(&self.0) {
            Some(FileUse::Aliases(count)) if *count > 1 => *count -= 1,
            _ => {
                uses.remove(&self.0);
            }
        }
    }
}

fn uncertain_lock() -> sqarvo_common::Error {
    sqarvo_common::Error::unsupported(
        sqarvo_common::ErrorCode::CAPABILITY_UNSUPPORTED,
        "Could not verify a common SQLite locking domain during Empty Table",
    )
}

pub(crate) fn track_session(
    connection: &Connection,
    verified: bool,
) -> sqarvo_common::Result<Option<Reservation>> {
    if verified || connection.path() == Some("") {
        return Ok(None);
    }
    // Use SQLite's live handle, not a second lookup of an alias that may
    // already point elsewhere. A missing identity cannot authorize a write.
    register_alias(opened_file(connection, c"main").map(|(id, _)| id)).map(Some)
}

fn register_alias(id: Option<FileIdInfo>) -> sqarvo_common::Result<Reservation> {
    let mut uses = ACTIVE.lock().map_err(|_| uncertain_lock())?;
    add_alias(&mut uses, id.clone())?;
    Ok(Reservation(id))
}

fn add_alias(uses: &mut FileUses, id: Option<FileIdInfo>) -> sqarvo_common::Result<()> {
    if id.is_none()
        && uses
            .values()
            .any(|usage| matches!(usage, FileUse::Clearing))
    {
        return Err(uncertain_lock());
    }
    match uses.get_mut(&id) {
        Some(FileUse::Clearing) => return Err(uncertain_lock()),
        Some(FileUse::Aliases(count)) => *count += 1,
        None => {
            uses.insert(id, FileUse::Aliases(1));
        }
    }
    Ok(())
}

pub(super) fn reserve_write(connection: &Connection) -> sqarvo_common::Result<Option<Reservation>> {
    if connection.path() == Some("") {
        return Ok(None);
    }
    let (id, _) = opened_file(connection, c"main").ok_or_else(uncertain_lock)?;
    let mut uses = ACTIVE.lock().map_err(|_| uncertain_lock())?;
    begin_clear(&mut uses, id.clone())?;
    Ok(Some(Reservation(Some(id))))
}

fn begin_clear(uses: &mut FileUses, id: FileIdInfo) -> sqarvo_common::Result<()> {
    let key = Some(id);
    if uses.contains_key(&None) || uses.contains_key(&key) {
        return Err(uncertain_lock());
    }
    uses.insert(key, FileUse::Clearing);
    Ok(())
}

/// The SQLite actor owns the live attachments. Keep the old guards until all
/// replacements have been acquired, including on a partially failed script.
#[derive(Default)]
pub(crate) struct Attachments {
    phase: Arc<Mutex<AttachPhase>>,
    // Keep a slot even for a private or read-only database. SQLite appends
    // exactly one new slot per ATTACH and compacts the array on DETACH.
    guards: Mutex<Vec<Option<Reservation>>>,
}

/// Explicit ATTACH is authorized at prepare time. VACUUM INTO prepares an
/// internal ATTACH during `sqlite3_step`, before checking the output size.
/// Neither path may open a file until the unknown-file reservation is held.
#[derive(Default)]
enum AttachPhase {
    #[default]
    Preparing,
    Explicit,
    Stepping(Option<Reservation>),
    Denied,
}

impl AttachPhase {
    fn authorize(&mut self) -> rusqlite::hooks::Authorization {
        use rusqlite::hooks::Authorization;
        match self {
            Self::Preparing | Self::Explicit => *self = Self::Explicit,
            Self::Stepping(Some(_)) => {} // Already covered, e.g. a reprepare.
            Self::Stepping(None) => {
                let Ok(guard) = register_alias(None) else {
                    *self = Self::Denied;
                    return Authorization::Deny;
                };
                *self = Self::Stepping(Some(guard));
            }
            Self::Denied => return Authorization::Deny,
        }
        Authorization::Allow
    }
}

impl Attachments {
    /// SQLite knows which statements can open an attachment, even when the
    /// filename is an expression or a bound parameter (no authorizer argument).
    pub(crate) fn watch(&self, connection: &mut Connection) -> sqarvo_common::Result<()> {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        let phase = Arc::clone(&self.phase);
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(
                    ctx.action,
                    AuthAction::Attach { .. }
                        | AuthAction::Unknown {
                            code: ffi::SQLITE_ATTACH,
                            ..
                        }
                ) {
                    // Never call SQLite from this callback or hold the mutex
                    // across a native step. A denied internal prepare must
                    // stop the open here, not at the next catalog refresh.
                    return phase
                        .lock()
                        .map_or(Authorization::Deny, |mut phase| phase.authorize());
                }
                Authorization::Allow
            }))
            .map_err(|_| uncertain_lock())
    }

    // Discard explicit ATTACH markers from script lookahead before the
    // executable prepare. An in-flight reservation belongs to refresh.
    pub(crate) fn reset_probe(&self) {
        if let Ok(mut phase) = self.phase.lock()
            && matches!(*phase, AttachPhase::Explicit)
        {
            *phase = AttachPhase::Preparing;
        }
    }

    /// ATTACH may recover a hot journal before the file ID is observable.
    /// Exclude clears for the entire open, including interrupted steps,
    /// until refresh has installed the actual writable-file reservations.
    pub(crate) fn before_step(&self) -> sqarvo_common::Result<()> {
        let mut phase = self.phase.lock().map_err(|_| uncertain_lock())?;
        let opening = match *phase {
            AttachPhase::Preparing => None,
            AttachPhase::Explicit => Some(register_alias(None)?),
            AttachPhase::Stepping(_) | AttachPhase::Denied => return Err(uncertain_lock()),
        };
        *phase = AttachPhase::Stepping(opening);
        Ok(())
    }

    pub(crate) fn refresh(&self, connection: &Connection) -> sqarvo_common::Result<()> {
        let mut previous = self.guards.lock().map_err(|_| lost_session(connection))?;
        let mut current = Vec::new();
        // SQLite slots 0 and 1 are main and temp. Only this actor steps the
        // connection. Read SQLite's actual catalogs instead of parsing SQL.
        for index in 2.. {
            // SAFETY: The connection outlives all lookups. SQLite owns the
            // names, which are copied before another statement can run.
            #[allow(unsafe_code)]
            let name = unsafe {
                let db = connection.handle();
                let name = ffi::sqlite3_db_name(db, index);
                if name.is_null() {
                    break;
                }
                let filename = ffi::sqlite3_db_filename(db, name);
                if (!filename.is_null() && *filename == 0)
                    || ffi::sqlite3_db_readonly(db, name) == 1
                {
                    current.push(None);
                    continue;
                }
                CStr::from_ptr(name).to_owned()
            };
            let id = opened_file(connection, &name).map(|(id, _)| id);
            match register_alias(id) {
                Ok(guard) => current.push(Some(guard)),
                Err(error) => {
                    // Undo only the new ATTACH. Bind its actual catalog name
                    // as a value; never reconstruct or replay the user's SQL.
                    if current.len() == previous.len()
                        && let Ok(alias) = name.to_str()
                        && connection.execute("DETACH DATABASE ?1", [alias]).is_ok()
                    {
                        self.finish_step(connection)?;
                        return Err(error);
                    }
                    return Err(lost_session(connection));
                }
            }
        }
        *previous = current;
        self.finish_step(connection)
    }

    fn finish_step(&self, connection: &Connection) -> sqarvo_common::Result<()> {
        let mut phase = self.phase.lock().map_err(|_| lost_session(connection))?;
        // Preserve the same conflict code for explicit and internal ATTACH.
        if matches!(std::mem::take(&mut *phase), AttachPhase::Denied) {
            return Err(uncertain_lock());
        }
        Ok(())
    }

    // QueryState is also held by the client. Release at actor exit, even if
    // the client retains the closed session or the worker unwinds.
    pub(crate) fn lifetime(&self) -> impl Drop + '_ {
        struct OnExit<'a>(&'a Attachments);
        impl Drop for OnExit<'_> {
            fn drop(&mut self) {
                self.0
                    .guards
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                *self
                    .0
                    .phase
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = AttachPhase::Preparing;
            }
        }
        OnExit(self)
    }
}

// An untracked attachment cannot remain available for a later command.
// Report transaction loss to the manager before the actor rolls back and exits.
fn lost_session(connection: &Connection) -> sqarvo_common::Error {
    use sqarvo_common::{Error, ErrorCode};
    if connection.is_autocommit() {
        Error::not_found(
            ErrorCode::SESSION_NOT_FOUND,
            "SQLite attachment cleanup failed; reconnect",
        )
    } else {
        Error::failed_precondition(
            ErrorCode::TRANSACTION_FAILED,
            "SQLite attachment cleanup failed; the transaction cannot continue. Reconnect",
        )
    }
}

fn opened_file(connection: &Connection, catalog: &CStr) -> Option<(FileIdInfo, bool)> {
    let mut handle: *mut c_void = ptr::null_mut();
    let mut vfs: *mut ffi::sqlite3_vfs = ptr::null_mut();
    // SAFETY: SQLite owns the database, filename, and VFS for these calls.
    // Each file control receives a writable slot of the documented type.
    // The returned HANDLE is borrowed and no private layout is accessed.
    #[allow(unsafe_code)]
    let (code, locking) = unsafe {
        let db = connection.handle();
        let filename = ffi::sqlite3_db_filename(db, catalog.as_ptr());
        // URI options can bypass pager locking even with a locking VFS.
        if CStr::from_ptr(ffi::sqlite3_sourceid()) != LOCKING_VFS_SOURCE
            || filename.is_null()
            || ffi::sqlite3_file_control(
                db,
                catalog.as_ptr(),
                ffi::SQLITE_FCNTL_VFS_POINTER,
                ptr::from_mut(&mut vfs).cast(),
            ) != ffi::SQLITE_OK
            || vfs.is_null()
        {
            return None;
        }
        let supports_locking = vfs == ffi::sqlite3_vfs_find(c"win32".as_ptr())
            || vfs == ffi::sqlite3_vfs_find(c"win32-longpath".as_ptr());
        // Non-locking instances can still identify the file for exclusion.
        // They must never authorize an action.
        if !supports_locking
            && vfs != ffi::sqlite3_vfs_find(c"win32-none".as_ptr())
            && vfs != ffi::sqlite3_vfs_find(c"win32-longpath-none".as_ptr())
        {
            return None;
        }
        let locking = supports_locking
            && ffi::sqlite3_uri_boolean(filename, c"nolock".as_ptr(), 0) == 0
            && ffi::sqlite3_uri_boolean(filename, c"immutable".as_ptr(), 0) == 0;
        let code = ffi::sqlite3_file_control(
            db,
            catalog.as_ptr(),
            ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            ptr::from_mut(&mut handle).cast(),
        );
        (code, locking)
    };
    if code != ffi::SQLITE_OK {
        return None;
    }
    Some((file_id(handle)?, locking))
}

fn verified_file(
    connection: &Connection,
    catalog: &str,
    path: &str,
) -> Option<(FileIdInfo, std::fs::File)> {
    if !Path::new(path).is_absolute() {
        return None;
    }
    let catalog = CString::new(catalog).ok()?;
    let (opened, locking) = opened_file(connection, &catalog)?;
    if !locking {
        return None;
    }
    // A file symlink does not increase NumberOfLinks. Open the last component
    // itself so its attributes and ID cannot silently refer to its target.
    let reopened = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    if !direct_database_name(
        reopened.metadata().ok()?.file_attributes(),
        Path::new(path),
        &Path::new(path).canonicalize().ok()?,
    ) || file_id(reopened.as_raw_handle())? != opened
    {
        return None;
    }
    Some((opened, reopened))
}

// SQLite derives sidecar names from the filename it opened. A DOS short
// filename can identify the same database but derive different sidecars.
fn direct_database_name(attributes: u32, requested: &Path, resolved: &Path) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && requested
            .file_name()
            .zip(resolved.file_name())
            .is_some_and(|(name, actual)| name.eq_ignore_ascii_case(actual))
}

// Unknown ATTACH targets exclude all file clears during the native open.
// Keep scenarios using the process-wide registry independent of test order.
#[cfg(test)]
pub(crate) static REGISTRY_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_action::{EditTransaction, ProtectedEditor, TableAction, verify_main_file};
    use rusqlite::{OpenFlags, TransactionBehavior};
    use sqarvo_common::{ErrorCode, SessionId};
    use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName};

    fn execute(
        db: &Connection,
        transaction: EditTransaction,
        object: &ObjectRef,
        action: TableAction,
        editors: &[ProtectedEditor],
    ) -> sqarvo_common::Result<()> {
        let mut guard = None;
        let result =
            crate::table_action::execute(db, transaction, object, action, editors, &mut guard);
        assert!(db.is_autocommit());
        result
    }

    #[test]
    fn windows_file_domain_filters_reparse_and_short_names() {
        let name = Path::new(r"C:\data\database-long.sqlite");
        let normalized = Path::new(r"\\?\C:\data\Database-long.sqlite");
        let short = Path::new(r"C:\data\DATABA~1.SQL");
        assert!(direct_database_name(0x20, name, normalized));
        assert!(!direct_database_name(0x420, name, normalized));
        assert!(!direct_database_name(0x20, short, normalized));
    }

    #[test]
    fn windows_file_domain_matches_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.sqlite");
        let alias = dir.path().join("alias.sqlite");
        let connection = Connection::open(&original).unwrap();
        std::fs::hard_link(&original, &alias).unwrap();

        let domain = verified_domain(&connection, "main", original.to_str().unwrap()).unwrap();
        let independent = Connection::open(&alias).unwrap();
        assert_eq!(
            verified_domain(&independent, "main", independent.path().unwrap()).as_ref(),
            Some(&domain)
        );
        assert_eq!(
            verified_domain(&connection, "main", alias.to_str().unwrap()),
            Some(domain)
        );
        let write =
            rusqlite::Transaction::new_unchecked(&connection, TransactionBehavior::Immediate)
                .unwrap();
        let busy = independent
            .execute_batch("PRAGMA busy_timeout=0; BEGIN IMMEDIATE")
            .unwrap_err();
        assert_eq!(busy.sqlite_error_code(), Some(ffi::ErrorCode::DatabaseBusy));
        assert!(independent.is_autocommit());
        write.rollback().unwrap();
        assert!(connection.is_autocommit());
    }

    #[test]
    fn windows_file_domain_rejects_wal_aliases_before_delete() {
        check_wal_alias(false);
    }

    #[test]
    #[ignore = "requires Windows file symlink creation permission"]
    fn windows_file_domain_rejects_wal_file_symlink() {
        check_wal_alias(true);
    }

    fn check_wal_alias(symlink: bool) {
        let _isolation = REGISTRY_TEST.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.sqlite");
        let alias = dir.path().join("alias.sqlite");
        let writer = Connection::open(&original).unwrap();
        let mode: String = writer
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        writer
            .execute_batch(
                "PRAGMA foreign_keys=ON; CREATE TABLE target(id INTEGER);
                 INSERT INTO target VALUES(42); PRAGMA wal_checkpoint(TRUNCATE)",
            )
            .unwrap();
        if symlink {
            std::os::windows::fs::symlink_file(&original, &alias).unwrap();
        } else {
            std::fs::hard_link(&original, &alias).unwrap();
        }
        let other = Connection::open(&alias).unwrap();
        let alias_session = track_session(
            &other,
            verified_domain(&other, "main", other.path().unwrap()).is_some(),
        )
        .unwrap();
        assert_eq!(alias_session.is_some(), symlink);
        other
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=0")
            .unwrap();
        let mode: String = other
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let object = ObjectRef {
            session_id: SessionId::new(),
            qualified_name: QualifiedName::new(Some("main".into()), None, "target"),
            kind: ObjectKind::Table,
        };
        let empty =
            |db: &Connection| execute(db, EditTransaction::None, &object, TableAction::Empty, &[]);
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(main_write_transaction(&writer));
        let error = empty(&other).unwrap_err();
        assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        assert!(other.is_autocommit());
        assert!(main_write_transaction(&writer));
        writer.execute_batch("ROLLBACK").unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(
            empty(&writer).unwrap_err().code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
        assert!(main_write_transaction(&other));
        other.execute_batch("ROLLBACK").unwrap();
        for db in [&writer, &other] {
            assert!(db.is_autocommit());
            let value: i64 = db
                .query_row("SELECT id FROM target", [], |row| row.get(0))
                .unwrap();
            assert_eq!(value, 42);
        }
        drop(other);
        drop(alias_session);
        std::fs::remove_file(&alias).unwrap();
        empty(&writer).unwrap();
        assert!(writer.is_autocommit());
        let count: i64 = writer
            .query_row("SELECT count(*) FROM target", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn windows_file_domain_guards_unverified_session_until_disconnect() {
        use crate::session::SqliteSession;
        use sqarvo_driver_api::DriverSession;
        let _isolation = REGISTRY_TEST.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.sqlite");
        let normal = Connection::open(&path).unwrap();
        normal.execute_batch(
            "PRAGMA foreign_keys=ON; CREATE TABLE target(id INTEGER); INSERT INTO target VALUES(42)"
        ).unwrap();
        let object = ObjectRef {
            session_id: SessionId::new(),
            qualified_name: QualifiedName::new(Some("main".into()), None, "target"),
            kind: ObjectKind::Table,
        };
        let empty = || {
            execute(
                &normal,
                EditTransaction::None,
                &object,
                TableAction::Empty,
                &[],
            )
        };
        let alias = Connection::open(&path).unwrap();
        // Exercise the unknown-domain path without needing a symlink privilege.
        let first = track_session(&alias, false).unwrap().unwrap();
        let uri = format!(
            "file:/{}?nolock=1",
            path.to_str().unwrap().replace('\\', "/")
        );
        let second = SqliteSession::connect(uri, false).await.unwrap();
        drop(first);
        assert_eq!(
            empty().unwrap_err().code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
        assert!(normal.is_autocommit());
        let value: i64 = normal
            .query_row("SELECT id FROM target", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, 42);
        let unrelated = Connection::open(dir.path().join("other.sqlite")).unwrap();
        assert!(reserve_write(&unrelated).is_ok());
        second.close().await.unwrap();
        let action = reserve_write(&normal).unwrap();
        assert!(track_session(&alias, false).is_err());
        drop(action);
        empty().unwrap();
    }

    #[tokio::test]
    async fn windows_file_domain_tracks_writable_attachments_to_detach_and_exit() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{DriverSession, ExecuteRequest, driver::QueryCancellation};
        let _isolation = REGISTRY_TEST.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attached.sqlite");
        let target = Connection::open(&path).unwrap();
        target
            .execute_batch(
                "PRAGMA foreign_keys=ON; CREATE TABLE t(id INTEGER); INSERT INTO t VALUES(42)",
            )
            .unwrap();
        let other = Connection::open(dir.path().join("other.sqlite")).unwrap();
        let session = SqliteSession::connect(":memory:".into(), false)
            .await
            .unwrap();
        let request = |sql: &str| ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: Some(10),
            timeout: None,
        };
        let attach = format!(
            "ATTACH DATABASE 'file:/{}?nolock=1' AS aux",
            path.to_str()
                .unwrap()
                .replace('\\', "/")
                .replace('\'', "''")
        );
        let object = ObjectRef {
            session_id: SessionId::new(),
            qualified_name: QualifiedName::new(Some("main".into()), None, "t"),
            kind: ObjectKind::Table,
        };
        let empty = || {
            execute(
                &target,
                EditTransaction::None,
                &object,
                TableAction::Empty,
                &[],
            )
        };
        session.execute(request(&attach)).await.unwrap();
        assert_eq!(
            empty().unwrap_err().code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
        assert!(target.is_autocommit());
        assert!(reserve_write(&other).is_ok());
        let check = session
            .execute(request("SELECT id FROM aux.t"))
            .await
            .unwrap();
        assert_eq!(check.first_batch.unwrap().rows.len(), 1);
        assert!(
            session
                .execute(request("DETACH missing_alias"))
                .await
                .is_err()
        );
        assert!(reserve_write(&target).is_err());
        session.execute(request("DETACH aux")).await.unwrap();
        assert!(reserve_write(&target).is_ok());

        // A later statement failure does not undo a successful ATTACH.
        let script = format!("{attach}; INSERT INTO nonexistent_table VALUES(1)");
        assert!(session.execute(request(&script)).await.is_err());
        assert!(reserve_write(&target).is_err());
        let file = request("DETACH aux; ATTACH ':memory:' AS scratch");
        let cancel = QueryCancellation::new(file.query_id);
        session
            .dispatch_script(file, cancel)
            .unwrap()
            .await
            .unwrap();
        assert!(reserve_write(&target).is_ok());
        let file = request(&attach);
        let cancel = QueryCancellation::new(file.query_id);
        session
            .dispatch_script(file, cancel)
            .unwrap()
            .await
            .unwrap();
        assert!(reserve_write(&target).is_err());
        session.close().await.unwrap();
        assert_eq!(
            target
                .query_row("SELECT id FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        empty().unwrap();
    }

    #[test]
    fn windows_file_domain_failed_detach_reports_transaction_loss() {
        use rusqlite::hooks::{AuthContext, Authorization};
        let _isolation = REGISTRY_TEST.blocking_lock();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.sqlite");
        let target = Connection::open(&path).unwrap();
        let _action = reserve_write(&target).unwrap().unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("BEGIN; CREATE TABLE staged(id INTEGER)")
            .unwrap();
        db.execute("ATTACH ?1 AS aux", [path.to_str().unwrap()])
            .unwrap();
        // Bound DETACH arguments need not be available to the prepare hook.
        // Reject all prepares only within the cleanup attempt.
        db.authorizer(Some(|_: AuthContext<'_>| Authorization::Deny))
            .unwrap();
        let attachments = Attachments::default();
        assert_eq!(
            attachments.refresh(&db).unwrap_err().code(),
            ErrorCode::TRANSACTION_FAILED
        );
        db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        db.execute_batch("ROLLBACK").unwrap();
        db.authorizer(Some(|_: AuthContext<'_>| Authorization::Deny))
            .unwrap();
        assert_eq!(
            attachments.refresh(&db).unwrap_err().code(),
            ErrorCode::SESSION_NOT_FOUND
        );
    }

    #[tokio::test]
    async fn windows_file_domain_cancelled_file_keeps_attachment_until_detach() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{DriverSession, ExecuteRequest, driver::QueryCancellation};
        use tokio::time::{Duration, sleep, timeout};
        let _isolation = REGISTRY_TEST.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancel.sqlite");
        let target = Connection::open(&path).unwrap();
        target.execute_batch("CREATE TABLE t(id INTEGER)").unwrap();
        let session = SqliteSession::connect(":memory:".into(), false)
            .await
            .unwrap();
        let request = |sql| ExecuteRequest {
            query_id: QueryId::new(),
            sql,
            max_rows: None,
            timeout: None,
        };
        let path = path
            .to_str()
            .unwrap()
            .replace('\'', "''")
            .replace('\\', "/");
        let file = request(format!(
            "ATTACH '{path}' AS aux;
             WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i < 100000000)
             SELECT sum(i) FROM n;
             INSERT INTO aux.t VALUES(1); DETACH aux"
        ));
        let cancel = QueryCancellation::new(file.query_id);
        let reply = session.dispatch_script(file, cancel.clone()).unwrap();
        // Wait for the actual ATTACH, without racing it for the write reservation.
        let id = Some(opened_file(&target, c"main").unwrap().0);
        timeout(Duration::from_secs(5), async {
            while !ACTIVE.lock().unwrap().contains_key(&id) {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
        let error = timeout(Duration::from_secs(5), reply)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
        assert!(reserve_write(&target).is_err());
        session.execute(request("DETACH aux".into())).await.unwrap();
        assert!(reserve_write(&target).is_ok());
        assert_eq!(
            target
                .query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        // Once SQLite confirms read-only mode, the open no longer excludes a clear.
        session
            .execute(request(format!("ATTACH 'file:/{path}?mode=ro' AS aux")))
            .await
            .unwrap();
        let _action = reserve_write(&target).unwrap().unwrap();
        session.close().await.unwrap();
    }

    #[test]
    fn windows_file_domain_independent_deletes_can_overlap() {
        let _isolation = REGISTRY_TEST.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let left = Connection::open(dir.path().join("left.sqlite")).unwrap();
        let right = Connection::open(dir.path().join("right.sqlite")).unwrap();
        let left_action = reserve_write(&left).unwrap().unwrap();
        let _right_action = reserve_write(&right).unwrap().unwrap();
        assert!(reserve_write(&left).is_err());
        drop(left_action);
        assert!(reserve_write(&left).is_ok());
    }

    #[tokio::test]
    async fn windows_file_domain_conflict_preserves_open_transaction() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{
            DriverSession, ExecuteRequest, IsolationLevel, TransactionOptions,
        };
        let _isolation = REGISTRY_TEST.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clearing.sqlite");
        let target = Connection::open(&path).unwrap();
        let action = reserve_write(&target).unwrap().unwrap();
        let main = dir.path().join("active.sqlite");
        let session = SqliteSession::connect(main.to_str().unwrap().into(), false)
            .await
            .unwrap();
        let request = |sql: &str| ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: Some(10),
            timeout: None,
        };
        session
            .execute(request("CREATE TABLE staged(id INTEGER)"))
            .await
            .unwrap();
        let tx = session
            .begin_transaction(TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: false,
            })
            .await
            .unwrap();
        session
            .execute(request("INSERT INTO staged VALUES(42)"))
            .await
            .unwrap();
        let attach = format!(
            "ATTACH '{}' AS \"a.b\"",
            path.to_str().unwrap().replace('\'', "''")
        );
        let rejected = session.execute(request(&attach)).await.unwrap_err();
        assert_eq!(rejected.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        let visible = session
            .execute(request("SELECT id FROM staged"))
            .await
            .unwrap();
        assert_eq!(visible.first_batch.unwrap().rows.len(), 1);
        session.rollback_transaction(&tx).await.unwrap();
        let visible = session
            .execute(request("SELECT id FROM staged"))
            .await
            .unwrap();
        assert_eq!(
            visible.first_batch.unwrap().rows,
            Vec::<sqarvo_driver_api::Row>::new()
        );
        drop(action);
        session.execute(request(&attach)).await.unwrap();
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn windows_file_domain_rejects_attach_during_clear_before_script_write() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{DriverSession, ExecuteRequest};
        let _isolation = REGISTRY_TEST.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.sqlite");
        let target = Connection::open(&path).unwrap();
        target.execute_batch("CREATE TABLE t(id INTEGER)").unwrap();
        let action = reserve_write(&target).unwrap().unwrap();
        let alias = SqliteSession::connect(":memory:".into(), false)
            .await
            .unwrap();
        let sql = format!(
            "ATTACH '{}' AS aux; INSERT INTO aux.t VALUES(42)",
            path.to_str().unwrap().replace('\'', "''")
        );
        let result = alias
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql,
                max_rows: Some(1),
                timeout: None,
            })
            .await;
        assert_eq!(
            result.unwrap_err().code(),
            ErrorCode::CAPABILITY_UNSUPPORTED
        );
        alias.close().await.unwrap();
        drop(action);
        assert!(reserve_write(&target).is_ok());
        assert_eq!(
            target
                .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    fn empty_target(writer: &Connection) -> sqarvo_common::Result<()> {
        let object = ObjectRef {
            session_id: SessionId::new(),
            qualified_name: QualifiedName::new(Some("main".into()), None, "target"),
            kind: ObjectKind::Table,
        };
        execute(
            writer,
            EditTransaction::None,
            &object,
            TableAction::Empty,
            &[],
        )
    }

    #[tokio::test]
    async fn windows_file_domain_failed_open_and_confirmed_rollback_release_guards() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{DriverSession, ExecuteRequest};

        let _isolation = REGISTRY_TEST.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let target = Connection::open(dir.path().join("rollback.sqlite")).unwrap();
        target
            .execute_batch(
                "PRAGMA foreign_keys=ON; CREATE TABLE target(id INTEGER);
             INSERT INTO target VALUES(1),(2);
             CREATE TRIGGER keep_one BEFORE DELETE ON target WHEN old.id=2
             BEGIN SELECT RAISE(IGNORE); END",
            )
            .unwrap();
        let session = SqliteSession::connect(":memory:".into(), false)
            .await
            .unwrap();
        let failed = session
            .execute(ExecuteRequest {
                query_id: QueryId::new(),
                sql: "ATTACH ':memory:' AS main".into(),
                max_rows: None,
                timeout: None,
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(
            empty_target(&target).unwrap_err().code(),
            ErrorCode::from_static("table_data.rows_remain")
        );
        assert_eq!(
            target
                .query_row("SELECT count(*) FROM target", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        target.execute_batch("DROP TRIGGER keep_one").unwrap();
        empty_target(&target).unwrap();
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn windows_file_domain_real_clear_excludes_attach_before_native_open() {
        check_clear_conflict("ATTACH ?1 AS aux", "ATTACH '{}' || '' AS aux").await;
    }

    #[tokio::test]
    async fn windows_file_domain_real_clear_excludes_vacuum_into_before_native_open() {
        check_clear_conflict("VACUUM main INTO ?1", "VACUUM INTO '{}' || ''").await;
    }

    async fn check_clear_conflict(parameterized: &str, expression: &str) {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{
            DriverSession, ExecuteRequest, ParameterizedExecuteRequest, Value,
            driver::QueryCancellation,
        };
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        let _isolation = REGISTRY_TEST.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clearing.sqlite");
        let journal = dir.path().join("clearing.sqlite-journal");
        let mut writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE;
             CREATE TABLE target(id INTEGER); INSERT INTO target VALUES(42)",
            )
            .unwrap();
        let (entered, committing) = sync_channel(1);
        let (release, wait) = sync_channel(1);
        writer
            .commit_hook(Some(move || {
                entered.send(()).is_err() || wait.recv_timeout(Duration::from_secs(10)).is_err()
            }))
            .unwrap();
        let clear = std::thread::spawn(move || empty_target(&writer));
        committing.recv_timeout(Duration::from_secs(10)).unwrap();
        let before = std::fs::read(&journal).unwrap();
        assert_ne!(before.len(), 0);
        let alias = SqliteSession::connect(":memory:".into(), false)
            .await
            .unwrap();
        let uri = format!(
            "file:/{}?vfs=win32-none&nolock=1",
            path.to_str().unwrap().replace('\\', "/")
        );
        let request = |sql| ExecuteRequest {
            query_id: QueryId::new(),
            sql,
            max_rows: None,
            timeout: None,
        };
        let conflict = alias
            .execute_parameterized(ParameterizedExecuteRequest {
                query_id: QueryId::new(),
                sql: parameterized.into(),
                params: vec![Value::Text(uri.clone())],
                max_rows: None,
                timeout: None,
            })
            .await
            .unwrap_err();
        assert_eq!(conflict.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
        assert_eq!(std::fs::read(&journal).unwrap(), before);

        // A new file is observable even if a post-step DETACH succeeds.
        let absent = dir.path().join("must-not-be-created.sqlite");
        let path = absent.to_str().unwrap().replace('\'', "''");
        let sql = format!("SELECT 1; {}", expression.replace("{}", &path));
        for file in [false, true] {
            let req = request(sql.clone());
            let result = if file {
                let cancel = QueryCancellation::new(req.query_id);
                alias.dispatch_script(req, cancel).unwrap().await
            } else {
                alias.execute(req).await
            };
            assert!(!absent.exists());
            let error = result.unwrap_err();
            assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
            assert_eq!(error.statement_failure().unwrap().failed_index, 1);
        }
        release.send(()).unwrap();
        clear.join().unwrap().unwrap();
        assert!(!journal.exists());
        alias
            .execute(request(format!(
                "ATTACH '{}' AS aux",
                uri.replace('\'', "''")
            )))
            .await
            .unwrap();
        let check = alias
            .execute(request("SELECT id FROM aux.target".into()))
            .await
            .unwrap();
        assert_eq!(check.first_batch.unwrap().rows.len(), 0);
        alias.close().await.unwrap();
    }

    #[test]
    fn windows_file_domain_vacuum_failure_releases_opening() {
        let _isolation = REGISTRY_TEST.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonempty.sqlite");
        let target = Connection::open(&path).unwrap();
        target.execute_batch(
            "PRAGMA foreign_keys=ON; CREATE TABLE target(id INTEGER); INSERT INTO target VALUES(42)"
        ).unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        let attachments = Attachments::default();
        attachments.watch(&mut db).unwrap();
        attachments.reset_probe();
        let mut vacuum = db.prepare("VACUUM INTO ?1").unwrap();
        attachments.before_step().unwrap();
        assert!(vacuum.execute([path.to_str().unwrap()]).is_err());
        // SQLite has closed its internal attachment. Keep the opening guard
        // until the actor has reconciled catalogs, even on a failed step.
        assert!(reserve_write(&target).is_err());
        attachments.refresh(&db).unwrap();
        assert_eq!(
            target
                .query_row("SELECT id FROM target", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        empty_target(&target).unwrap();
    }

    #[tokio::test]
    async fn windows_file_domain_vacuum_cancel_releases_opening() {
        use crate::session::SqliteSession;
        use sqarvo_common::QueryId;
        use sqarvo_driver_api::{DriverSession, ExecuteRequest, driver::QueryCancellation};
        use tokio::time::{Duration, sleep, timeout};

        let _isolation = REGISTRY_TEST.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.sqlite");
        let output = dir.path().join("copy.sqlite");
        let db = Connection::open(&source).unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE;
             CREATE TABLE target(id INTEGER); INSERT INTO target VALUES(42)",
        )
        .unwrap();
        let session = SqliteSession::connect(source.to_str().unwrap().into(), false)
            .await
            .unwrap();
        let request = |sql| ExecuteRequest {
            query_id: QueryId::new(),
            sql,
            max_rows: None,
            timeout: None,
        };
        session
            .execute(request("SELECT id FROM target".into()))
            .await
            .unwrap();
        // SQLite opens the output before taking its read lock on the source.
        // Hold that lock so the test cancels inside VACUUM, never before it.
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let file = request(format!(
            "VACUUM INTO '{}'; DELETE FROM target",
            output.to_str().unwrap().replace('\'', "''")
        ));
        let cancel = QueryCancellation::new(file.query_id);
        let reply = session.dispatch_script(file, cancel.clone()).unwrap();
        timeout(Duration::from_secs(3), async {
            while !output.exists() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert!(reserve_write(&db).is_err());
        cancel.cancel();
        db.execute_batch("ROLLBACK").unwrap();
        let error = timeout(Duration::from_secs(5), reply)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
        assert!(reserve_write(&db).is_ok());
        assert_eq!(
            db.query_row("SELECT id FROM target", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        // The same actor must be able to complete a second internal ATTACH.
        let retry = dir.path().join("retry.sqlite");
        session
            .execute(request(format!(
                "VACUUM INTO '{}'",
                retry.to_str().unwrap().replace('\'', "''")
            )))
            .await
            .unwrap();
        let copy = Connection::open_with_flags(&retry, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            copy.query_row("SELECT id FROM target", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        empty_target(&db).unwrap();
        session.close().await.unwrap();
    }

    #[test]
    fn windows_file_domain_missing_identity_is_never_private() {
        let mut uses = FileUses::new();
        let a = FileIdInfo {
            volume_serial_number: 1,
            ..Default::default()
        };
        let b = FileIdInfo {
            volume_serial_number: 2,
            ..Default::default()
        };
        add_alias(&mut uses, None).unwrap();
        assert!(begin_clear(&mut uses, a.clone()).is_err());
        uses.clear();
        add_alias(&mut uses, Some(b.clone())).unwrap();
        begin_clear(&mut uses, a).unwrap();
        assert!(begin_clear(&mut uses, b).is_err());
        assert!(add_alias(&mut uses, None).is_err());
    }

    #[test]
    fn windows_file_domain_rejects_other_or_unknown_files() {
        let dir = tempfile::tempdir().unwrap();
        let connection = Connection::open(dir.path().join("original.sqlite")).unwrap();
        let other = dir.path().join("other.sqlite");
        let _other_connection = Connection::open(&other).unwrap();
        assert!(verified_domain(&connection, "main", other.to_str().unwrap()).is_none());
        assert!(verified_domain(&connection, "main", "relative.sqlite").is_none());
        assert!(verified_domain(&connection, "missing", other.to_str().unwrap()).is_none());
    }

    #[test]
    fn windows_file_domain_rejects_unlocked_writes_without_deleting_data() {
        let _isolation = REGISTRY_TEST.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.sqlite");
        let standard = Connection::open(&path).unwrap();
        standard
            .execute_batch("CREATE TABLE target (id INTEGER); INSERT INTO target VALUES (42)")
            .unwrap();

        let object = ObjectRef {
            session_id: SessionId::new(),
            qualified_name: QualifiedName::new(Some("main".into()), None, "target"),
            kind: ObjectKind::Table,
        };
        let uri = format!(
            "file:/{}?nolock=1",
            path.to_str().unwrap().replace('\\', "/")
        );
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI;
        for unlocked in [
            Connection::open_with_flags_and_vfs(&path, flags, "win32-none").unwrap(),
            Connection::open_with_flags_and_vfs(uri, flags, "win32").unwrap(),
        ] {
            unlocked.execute_batch("PRAGMA foreign_keys=ON").unwrap();
            unlocked.execute_batch("BEGIN IMMEDIATE").unwrap();
            assert!(main_write_transaction(&unlocked));
            assert!(verify_main_file(&unlocked).is_err());
            unlocked.execute_batch("ROLLBACK").unwrap();

            let error = execute(
                &unlocked,
                EditTransaction::None,
                &object,
                TableAction::Empty,
                &[],
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::CAPABILITY_UNSUPPORTED);
            assert!(unlocked.is_autocommit());
            let value: i64 = standard
                .query_row("SELECT id FROM target", [], |row| row.get(0))
                .unwrap();
            assert_eq!(value, 42);
        }
    }
}
