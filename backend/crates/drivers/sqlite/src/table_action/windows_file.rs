//! Match the Windows VFS handle against the file currently named by the path.

use std::ffi::{CString, c_void};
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
    // SAFETY: The borrowed connection owns the SQLite handle throughout the
    // check. The bundled Windows VFS writes one borrowed HANDLE to this output
    // slot on success. We neither close it nor access SQLite's private layout.
    #[allow(unsafe_code)]
    let code = unsafe {
        ffi::sqlite3_file_control(
            connection.handle(),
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

    #[test]
    fn windows_file_domain_matches_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.sqlite");
        let alias = dir.path().join("alias.sqlite");
        let connection = Connection::open(&original).unwrap();
        std::fs::hard_link(&original, &alias).unwrap();

        let domain = verified_domain(&connection, "main", original.to_str().unwrap()).unwrap();
        assert_eq!(
            verified_domain(&connection, "main", alias.to_str().unwrap()),
            Some(domain)
        );
        super::super::verify_main_file(&connection).unwrap();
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
}
