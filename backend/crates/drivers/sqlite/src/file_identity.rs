//! Exact identity checks for the main database opened by SQLite's bundled VFS.

use std::path::Path;

use rusqlite::Connection;
use sqarvo_common::{Error, ErrorCategory, Result};

use crate::error::{SQLITE_FILE_CHANGED, SQLITE_IDENTITY_UNAVAILABLE};

// Windows builds parse stored settings, but do not implement descriptor verification.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy)]
pub(crate) struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let (device, inode) = value.split_once(':')?;
        Some(Self {
            device: device.parse().ok()?,
            inode: inode.parse().ok()?,
        })
    }

    pub(crate) fn verify_path(self, path: &Path) -> Result<()> {
        if path.canonicalize().map_err(|_| file_changed())? != path {
            return Err(file_changed());
        }
        self.verify_path_metadata(path)
    }

    /// Compare a saved literal path in the backend's own working directory.
    pub(crate) fn verify_path_metadata(self, path: &Path) -> Result<()> {
        let metadata = path.metadata().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                file_changed()
            } else {
                identity_unavailable()
            }
        })?;
        self.verify_metadata(&metadata)
    }

    #[cfg(unix)]
    fn verify_metadata(self, metadata: &std::fs::Metadata) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        if metadata.is_file() && metadata.dev() == self.device && metadata.ino() == self.inode {
            Ok(())
        } else {
            Err(file_changed())
        }
    }

    #[cfg(not(unix))]
    #[expect(
        clippy::unused_self,
        reason = "Match the Unix identity verifier on unsupported platforms"
    )]
    fn verify_metadata(self, _: &std::fs::Metadata) -> Result<()> {
        Err(identity_unavailable())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn verify_connection(self, connection: &Connection) -> Result<()> {
        use rusqlite::ffi;
        use std::ffi::{CStr, c_int};
        use std::ptr;

        // The stock Unix VFS keeps its descriptor in unixFile.h. The prefix below
        // is audited against the bundled SQLite 3.54.1 amalgamation. Refuse other
        // source IDs and VFSes before interpreting their private data.
        const SOURCE_ID: &CStr =
            c"2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76";

        #[repr(C)]
        struct UnixFilePrefix {
            methods: *const ffi::sqlite3_io_methods,
            vfs: *mut ffi::sqlite3_vfs,
            inode: *mut std::ffi::c_void,
            descriptor: c_int,
        }

        // SAFETY: SQLite owns the VFS and main file for the borrowed connection.
        // The source ID pins the C layout, and both VFS pointers must identify the
        // stock Unix implementation. The prefix is read without taking a mutable
        // reference or transferring ownership of the descriptor.
        #[allow(unsafe_code)]
        let descriptor = unsafe {
            if CStr::from_ptr(ffi::sqlite3_sourceid()) != SOURCE_ID {
                return Err(identity_unavailable());
            }
            let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
            let mut vfs: *mut ffi::sqlite3_vfs = ptr::null_mut();
            let mut file: *mut ffi::sqlite3_file = ptr::null_mut();
            let handle = connection.handle();
            if unix.is_null()
                || ffi::sqlite3_file_control(
                    handle,
                    c"main".as_ptr(),
                    ffi::SQLITE_FCNTL_VFS_POINTER,
                    ptr::from_mut(&mut vfs).cast(),
                ) != ffi::SQLITE_OK
                || vfs != unix
                || usize::try_from((*unix).szOsFile).unwrap_or(0)
                    < std::mem::size_of::<UnixFilePrefix>()
                || ffi::sqlite3_file_control(
                    handle,
                    c"main".as_ptr(),
                    ffi::SQLITE_FCNTL_FILE_POINTER,
                    ptr::from_mut(&mut file).cast(),
                ) != ffi::SQLITE_OK
                || file.is_null()
                || (*file).pMethods.is_null()
            {
                return Err(identity_unavailable());
            }
            let prefix = file.cast::<UnixFilePrefix>();
            if (*prefix).vfs != unix || (*prefix).descriptor < 0 {
                return Err(identity_unavailable());
            }
            (*prefix).descriptor
        };

        let metadata = std::fs::metadata(format!("/proc/self/fd/{descriptor}"))
            .map_err(|_| identity_unavailable())?;
        self.verify_metadata(&metadata)
    }

    #[cfg(not(target_os = "linux"))]
    #[expect(
        clippy::unused_self,
        reason = "The saved device/inode verifier requires Linux descriptors"
    )]
    pub(crate) fn verify_connection(self, _: &Connection) -> Result<()> {
        Err(identity_unavailable())
    }
}

pub(crate) fn file_changed() -> Error {
    Error::new(
        SQLITE_FILE_CHANGED,
        ErrorCategory::FailedPrecondition,
        "The selected SQLite file has changed. Open it again to confirm the file.",
    )
}

pub(crate) fn identity_unavailable() -> Error {
    Error::new(
        SQLITE_IDENTITY_UNAVAILABLE,
        ErrorCategory::FailedPrecondition,
        "Could not verify the identity of the SQLite file opened by the driver",
    )
}
