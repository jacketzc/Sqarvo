//! Files shared by the endpoint publisher and the Unix listener.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};

use crate::file_lock::{LockMode, try_lock};
use crate::restrict_to_owner;

const LOCK_SUFFIX: &str = ".sqarvo-lock";
pub(super) const PENDING_SUFFIX: &str = ".sqarvo-pending";

pub(super) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

pub(super) fn invalid_file() -> Error {
    Error::invalid_argument(
        ErrorCode::CONFIG_INVALID,
        "Invalid IPC file type, ownership, permissions or name",
    )
}

pub(super) fn busy() -> Error {
    Error::new(
        ErrorCode::TRANSPORT_FAILED,
        ErrorCategory::AlreadyExists,
        "The IPC path is in use by another process",
    )
}

/// An exclusive lock for one IPC pathname. The empty sidecar stays in place
/// after release so a contender can never lock a different inode for the same path.
pub struct IpcPathLock {
    path: PathBuf,
    _lock: File,
}

impl IpcPathLock {
    /// Validate the runtime directory and acquire ownership without waiting.
    pub fn acquire(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .filter(|name| {
                let name = name.to_string_lossy().to_ascii_lowercase();
                !name.ends_with(LOCK_SUFFIX)
                    && !name.ends_with(PENDING_SUFFIX)
                    && (!cfg!(windows) || (!name.contains(':') && !name.ends_with(['.', ' '])))
            })
            .ok_or_else(invalid_file)?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let path = private_directory(parent)?.join(name);
        let lock_path = sibling(&path, LOCK_SUFFIX);
        let file = match create_private_file(&lock_path)? {
            Some(file) => file,
            None => open_existing(&lock_path, OpenMode::Lock)?
                .ok_or_else(|| Error::from(io::Error::from(io::ErrorKind::NotFound)))?,
        };
        if !try_lock(&file, LockMode::Exclusive).map_err(Error::from)? {
            return Err(busy());
        }
        Ok(Self { path, _lock: file })
    }

    /// Absolute artifact path in the validated runtime directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn private_directory(parent: &Path) -> Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(Error::from)?;
    // Retain the validated absolute path even if a caller supplied a symlink
    // to the directory or changes its working directory.
    let directory = fs::canonicalize(parent).map_err(Error::from)?;
    if directory.parent().is_none() {
        return Err(invalid_file());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = effective_uid();
        // The filesystem root owner can be mapped to an overflow UID in a user namespace.
        let root_uid = fs::symlink_metadata("/").map_err(Error::from)?.uid();
        let mut private_ancestor = false;
        for ancestor in directory
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let metadata = fs::symlink_metadata(ancestor).map_err(Error::from)?;
            if !metadata.is_dir()
                || (!private_ancestor
                    && ((metadata.uid() != uid && metadata.uid() != root_uid)
                        || (metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0)))
            {
                return Err(invalid_file());
            }
            #[allow(
                clippy::verbose_bit_mask,
                reason = "Unix access modes are expressed as octal permission masks"
            )]
            let owner_only = metadata.mode() & 0o077 == 0;
            private_ancestor |= metadata.uid() == uid && owner_only;
        }
        let metadata = fs::symlink_metadata(&directory).map_err(Error::from)?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o1000 != 0 {
            return Err(invalid_file());
        }
    }
    restrict_to_owner(&directory)?;
    Ok(directory)
}

pub(super) fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

/// A newly created file with its private access controls already set.
pub(super) fn create_private_file(path: &Path) -> Result<Option<File>> {
    #[cfg(windows)]
    let created = crate::win_acl::apply::create_private_ipc_file(path)?;
    #[cfg(not(windows))]
    let created = match private_options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(Error::from)?;
            }
            Some(file)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
        Err(error) => return Err(Error::from(error)),
    };
    if let Some(file) = &created {
        require_private_file(file)?;
    }
    Ok(created)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenMode {
    Read,
    Lock,
    Remove,
}

/// Open and validate the actual file before reading it, locking it or removing it.
pub(super) fn open_existing(path: &Path, mode: OpenMode) -> Result<Option<File>> {
    let mut options = private_options();
    options.read(true).write(mode == OpenMode::Lock);
    #[cfg(windows)]
    if mode == OpenMode::Remove {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ};
        options.access_mode(FILE_GENERIC_READ | DELETE);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::from(error)),
    };
    require_private_file(&file)?;
    Ok(Some(file))
}

pub(super) fn require_private_file(file: &File) -> Result<()> {
    #[cfg(windows)]
    return crate::win_acl::apply::require_private_ipc_file(file);
    #[cfg(not(windows))]
    {
        let metadata = file.metadata().map_err(Error::from)?;
        if !metadata.is_file() {
            return Err(invalid_file());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != effective_uid()
                || metadata.mode() & 0o7777 != 0o600
                || metadata.nlink() != 1
            {
                return Err(invalid_file());
            }
        }
        Ok(())
    }
}

/// Remove the validated name while its publication lock is held.
#[cfg(not(windows))]
pub(super) fn remove_private_file(path: &Path, _file: &File) -> io::Result<()> {
    fs::remove_file(path)
}

/// Mark the validated handle for deletion, even if the name was replaced.
#[cfg(windows)]
pub(super) fn remove_private_file(_path: &Path, file: &File) -> io::Result<()> {
    crate::win_acl::apply::remove_ipc_file(file)
}

/// Effective owner of files created by the current process.
#[cfg(unix)]
#[allow(unsafe_code)] // geteuid only reads the process credential.
#[must_use]
pub fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments or memory preconditions.
    unsafe { libc::geteuid() }
}
