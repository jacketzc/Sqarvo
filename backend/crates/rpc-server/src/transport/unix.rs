//! Filesystem ownership and lifetime for pathname Unix listeners.

use std::fs::{self, Metadata, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;

use socket2::{Domain, SockAddr, Socket, Type};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_local_store::endpoint::{IpcPathLock, effective_uid};
use tokio::net::UnixListener;

/// Filesystem name owned by a Unix listener.
pub struct UnixSocket {
    lock: IpcPathLock,
    identity: SocketIdentity,
}

impl UnixSocket {
    pub(super) fn bind(path: &Path) -> Result<(UnixListener, Self)> {
        validate_path(path)?;
        let lock = IpcPathLock::acquire(path)?;
        let path = lock.path();
        validate_path(path)?;

        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !owned_socket(&metadata) {
                    return Err(Error::invalid_argument(
                        ErrorCode::CONFIG_INVALID,
                        "The IPC socket path is occupied by a file of unexpected type or ownership",
                    ));
                }
                if unix_listener_present(path)?
                    || !is_same_socket(path, SocketIdentity::from(&metadata))?
                {
                    return Err(Error::new(
                        ErrorCode::TRANSPORT_FAILED,
                        ErrorCategory::AlreadyExists,
                        "The IPC socket is in use by another process",
                    ));
                }
                fs::remove_file(path).map_err(Error::from)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::from(error)),
        }

        let listener = UnixListener::bind(path).map_err(Error::from)?;
        let metadata = fs::symlink_metadata(path).map_err(Error::from)?;
        let socket = Self {
            lock,
            identity: SocketIdentity::from(&metadata),
        };
        fs::set_permissions(socket.path(), Permissions::from_mode(0o600)).map_err(Error::from)?;
        Ok((listener, socket))
    }

    pub(super) fn path(&self) -> &Path {
        self.lock.path()
    }
}

impl Drop for UnixSocket {
    fn drop(&mut self) {
        let result = is_same_socket(self.path(), self.identity).and_then(|same| {
            if same {
                fs::remove_file(self.path()).map_err(Error::from)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            tracing::warn!(code = %error.code(), "Failed to clean up the Unix IPC socket");
        }
    }
}

fn validate_path(path: &Path) -> Result<()> {
    if path.to_str().is_none() {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "The IPC socket path must be valid UTF-8",
        ));
    }
    if path.as_os_str().len() >= 104 {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "The Unix socket path is too long (limit: approximately 104 bytes)",
        ));
    }
    Ok(())
}

fn owned_socket(metadata: &Metadata) -> bool {
    metadata.file_type().is_socket() && metadata.uid() == effective_uid() && metadata.nlink() == 1
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

impl From<&Metadata> for SocketIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

fn is_same_socket(path: &Path, original: SocketIdentity) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(current) => Ok(owned_socket(&current) && SocketIdentity::from(&current) == original),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::from(error)),
    }
}

/// Check for a listener without blocking on its accept queue. An ambiguous
/// error is returned to the caller, which must preserve the existing path.
pub fn unix_listener_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if owned_socket(&metadata) => {}
        Ok(_) => {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Invalid existing IPC socket type or ownership",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Error::from(error)),
    }
    let addr = SockAddr::unix(path).map_err(Error::from)?;
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(Error::from)?;
    socket.set_nonblocking(true).map_err(Error::from)?;
    match socket.connect(&addr) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
        Err(error) => Err(Error::from(error)),
    }
}
