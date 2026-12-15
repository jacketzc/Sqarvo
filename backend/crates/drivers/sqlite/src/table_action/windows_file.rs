//! Match the Windows VFS handle against the file currently named by the path.

use std::ffi::{CStr, CString, c_void};
use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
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
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_SHARE_READ_WRITE: u32 = 0x3;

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
    let reopened = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(path)
        .ok()?;
    if file_id(reopened.as_raw_handle())? != opened {
        return None;
    }
    Some(format!(
        "sqlite:win32:{:016x}:{:032x}",
        opened.volume_serial_number,
        u128::from_be_bytes(opened.file_id)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_action::{EditTransaction, TableAction, execute, verify_main_file};
    use rusqlite::{OpenFlags, TransactionBehavior};
    use sqarvo_common::{ErrorCode, SessionId};
    use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName};

    #[test]
    fn windows_file_domain_matches_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.sqlite");
        let alias = dir.path().join("alias.sqlite");
        let connection = Connection::open(&original).unwrap();
        std::fs::hard_link(&original, &alias).unwrap();

        let domain = verified_domain(&connection, "main", original.to_str().unwrap()).unwrap();
        let independent = Connection::open(&original).unwrap();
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
        verify_main_file(&write).unwrap();
        assert!(
            independent
                .execute_batch("PRAGMA busy_timeout=0; BEGIN IMMEDIATE")
                .is_err()
        );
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
