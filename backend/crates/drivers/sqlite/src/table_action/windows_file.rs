//! Match the Windows VFS handle against the file currently named by the path.

use std::ffi::{CStr, CString, c_void};
use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::Path;
use std::ptr;

use rusqlite::{Connection, ffi};

// Win32 FILE_ID_INFO and FILE_INFO_BY_HANDLE_CLASS::FileIdInfo.
#[derive(Default, PartialEq, Eq)]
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

fn verified_file(
    connection: &Connection,
    catalog: &str,
    path: &str,
) -> Option<(FileIdInfo, std::fs::File)> {
    if !Path::new(path).is_absolute() {
        return None;
    }
    let catalog = CString::new(catalog).ok()?;
    let mut handle: *mut c_void = ptr::null_mut();
    let mut vfs: *mut ffi::sqlite3_vfs = ptr::null_mut();
    // SAFETY: SQLite owns the database, filename, and VFS for these calls.
    // Each file control receives a writable slot of the documented type.
    // The returned HANDLE is borrowed and no private layout is accessed.
    #[allow(unsafe_code)]
    let code = unsafe {
        let db = connection.handle();
        let filename = ffi::sqlite3_db_filename(db, catalog.as_ptr());
        // URI options can bypass pager locking even with a locking VFS.
        if CStr::from_ptr(ffi::sqlite3_sourceid()) != LOCKING_VFS_SOURCE
            || filename.is_null()
            || ffi::sqlite3_uri_boolean(filename, c"nolock".as_ptr(), 0) != 0
            || ffi::sqlite3_uri_boolean(filename, c"immutable".as_ptr(), 0) != 0
            || ffi::sqlite3_file_control(
                db,
                catalog.as_ptr(),
                ffi::SQLITE_FCNTL_VFS_POINTER,
                ptr::from_mut(&mut vfs).cast(),
            ) != ffi::SQLITE_OK
            || vfs.is_null()
            || (vfs != ffi::sqlite3_vfs_find(c"win32".as_ptr())
                && vfs != ffi::sqlite3_vfs_find(c"win32-longpath".as_ptr()))
        {
            return None;
        }
        ffi::sqlite3_file_control(
            db,
            catalog.as_ptr(),
            ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            ptr::from_mut(&mut handle).cast(),
        )
    };
    if code != ffi::SQLITE_OK {
        return None;
    }
    let opened = file_id(handle)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_action::{EditTransaction, TableAction, execute, verify_main_file};
    use rusqlite::{OpenFlags, TransactionBehavior};
    use sqarvo_common::{ErrorCode, SessionId};
    use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName};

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
        if !symlink {
            assert_eq!(
                empty(&writer).unwrap_err().code(),
                ErrorCode::CAPABILITY_UNSUPPORTED
            );
        }
        for db in [&writer, &other] {
            assert!(db.is_autocommit());
            let value: i64 = db
                .query_row("SELECT id FROM target", [], |row| row.get(0))
                .unwrap();
            assert_eq!(value, 42);
        }
        drop(other);
        std::fs::remove_file(&alias).unwrap();
        empty(&writer).unwrap();
        assert!(writer.is_autocommit());
        let count: i64 = writer
            .query_row("SELECT count(*) FROM target", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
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
