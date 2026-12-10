//! 后端 IPC 端点描述。
//!
//! 前端启动后端后，从端点描述文件读取连接方式与 token。该文件必须
//! 只对当前用户可读：
//!
//! - Unix：父目录 0700，文件 0600，原子替换写入；
//! - Windows：显式 DACL——文件与父目录都只保留「当前用户 SID 完全控制」这一条
//!   ACE，并断开从父目录继承的 ACE（`SetNamedSecurityInfoW` +
//!   `PROTECTED_DACL_SECURITY_INFORMATION`，见 `win_acl`）。收紧失败按错误上抛，
//!   后端拒绝启动，不会「先写出去再说」。

use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sqarvo_common::{Error, ErrorCode, Result};
use time::OffsetDateTime;

mod files;

pub use files::IpcPathLock;
#[cfg(unix)]
pub use files::effective_uid;
use files::{
    OpenMode, PENDING_SUFFIX, busy, create_private_file, invalid_file, open_existing,
    remove_private_file, sibling,
};

const MAX_ENDPOINT_BYTES: u64 = 16 * 1024;

/// 传输方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// Unix 域套接字（Linux / macOS）。
    Unix,
    /// 回环 TCP（Windows，或开发调试）。
    Tcp,
}

/// 端点描述文件内容。
#[derive(Clone, Serialize, Deserialize)]
pub struct EndpointInfo {
    /// 传输方式。
    pub transport: TransportKind,
    /// Unix socket 路径。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    /// TCP 主机，只允许回环地址。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// TCP 端口。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// 会话 token（敏感）。
    pub token: String,
    /// 后端进程 ID，用于识别并清理崩溃残留。
    pub pid: u32,
    /// 协议版本。
    pub protocol_version: String,
    /// 后端版本。
    pub service_version: String,
    /// 写入时间（RFC 3339）。
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl fmt::Debug for EndpointInfo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EndpointInfo")
            .field("transport", &self.transport)
            .field("pid", &self.pid)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Exclusive right to publish an endpoint descriptor until backend shutdown.
pub struct EndpointPublication {
    lock: IpcPathLock,
    published: Option<File>,
}

impl EndpointPublication {
    /// Reserve the descriptor before binding a listener or writing new data.
    pub fn acquire(path: &Path) -> Result<Self> {
        Ok(Self {
            lock: IpcPathLock::acquire(path)?,
            published: None,
        })
    }

    /// Inspect a previously published descriptor. Unexpected files are preserved.
    pub fn previous(&self) -> Result<Option<EndpointInfo>> {
        read_existing(self.lock.path())
    }

    /// Publish the ready listener using the reserved path and remember the file
    /// identity for cleanup.
    pub fn publish(&mut self, info: &EndpointInfo) -> Result<()> {
        self.published = Some(write_locked(&self.lock, info)?);
        Ok(())
    }
}

impl Drop for EndpointPublication {
    fn drop(&mut self) {
        let Some(file) = self.published.take() else {
            return;
        };
        let cleanup = || -> Result<()> {
            let path = self.lock.path();
            let Some(current) = open_existing(path, OpenMode::Remove)? else {
                return Ok(());
            };
            if same_file(&file, &current).map_err(Error::from)? {
                remove_private_file(path, &current).map_err(Error::from)?;
            }
            Ok(())
        };
        if let Err(error) = cleanup() {
            tracing::warn!(code = %error.code(), "Failed to clean up the IPC endpoint descriptor");
        }
    }
}

#[cfg(unix)]
fn same_file(first: &File, second: &File) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let first = first.metadata()?;
    let second = second.metadata()?;
    Ok(first.dev() == second.dev() && first.ino() == second.ino())
}

#[cfg(windows)]
fn same_file(first: &File, second: &File) -> std::io::Result<bool> {
    use crate::win_acl::apply::ipc_file_identity;

    Ok(ipc_file_identity(first)? == ipc_file_identity(second)?)
}

#[cfg(not(any(unix, windows)))]
fn same_file(_first: &File, _second: &File) -> std::io::Result<bool> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Atomically write a private descriptor for callers that manage its lifetime.
pub fn write_endpoint_file(path: &Path, info: &EndpointInfo) -> Result<()> {
    let lock = IpcPathLock::acquire(path)?;
    write_locked(&lock, info)?;
    Ok(())
}

fn write_locked(lock: &IpcPathLock, info: &EndpointInfo) -> Result<File> {
    let path = lock.path();
    read_existing(path)?;
    let temporary = sibling(path, PENDING_SUFFIX);
    if let Some(pending) = open_existing(&temporary, OpenMode::Remove)? {
        remove_private_file(&temporary, &pending).map_err(Error::from)?;
    }

    let payload = serde_json::to_vec_pretty(info).map_err(|error| {
        Error::internal("Failed to serialize the endpoint descriptor").with_source(error)
    })?;
    if payload.len() as u64 > MAX_ENDPOINT_BYTES {
        return Err(invalid_file());
    }
    let mut file = create_private_file(&temporary)?.ok_or_else(busy)?;
    let result = (|| {
        file.write_all(&payload).map_err(Error::from)?;
        file.sync_all().map_err(Error::from)?;
        fs::rename(&temporary, path).map_err(Error::from)
    })();
    if let Err(error) = result {
        let cleanup = || -> Result<()> {
            if let Some(current) = open_existing(&temporary, OpenMode::Remove)?
                && same_file(&file, &current).map_err(Error::from)?
            {
                remove_private_file(&temporary, &current).map_err(Error::from)?;
            }
            Ok(())
        };
        if cleanup().is_err() {
            tracing::warn!("Failed to clean up an unpublished IPC endpoint descriptor");
        }
        return Err(error);
    }
    Ok(file)
}

/// Read a bounded descriptor from a private regular file.
pub fn read_endpoint_file(path: &Path) -> Result<EndpointInfo> {
    read_existing(path)?
        .ok_or_else(|| Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)))
}

fn read_existing(path: &Path) -> Result<Option<EndpointInfo>> {
    open_existing(path, OpenMode::Read)?.map(decode).transpose()
}

fn decode(file: File) -> Result<EndpointInfo> {
    let mut payload = Vec::new();
    file.take(MAX_ENDPOINT_BYTES + 1)
        .read_to_end(&mut payload)
        .map_err(Error::from)?;
    if payload.len() as u64 > MAX_ENDPOINT_BYTES {
        return Err(invalid_file());
    }
    serde_json::from_slice(&payload).map_err(|_| {
        Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Invalid endpoint descriptor file format",
        )
    })
}

/// 把本地存储文件的访问权限收紧到当前用户。
///
/// - Unix：`0600`；
/// - Windows：显式 DACL（仅当前用户 SID 完全控制、断开继承）。失败返回可分类
///   错误（`PermissionDenied` / `NotFound` / `Internal`），不会静默跳过。
pub(crate) fn restrict_file_to_owner(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(Error::from)?;
    }
    #[cfg(windows)]
    {
        crate::win_acl::apply::restrict_path(path, crate::win_acl::AclTarget::File)?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        // 既不是 Unix 也不是 Windows 的目标（目前不存在）没有可移植的等价机制；
        // 显式保留 no-op 而不是假装成功，调用方仍受 token 校验保护。
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(path: &Path) -> EndpointInfo {
        EndpointInfo {
            transport: TransportKind::Unix,
            socket_path: Some(path.display().to_string()),
            host: None,
            port: None,
            token: "a".repeat(64),
            pid: std::process::id(),
            protocol_version: "v1".to_owned(),
            service_version: "0.1.0".to_owned(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    #[test]
    fn endpoint_roundtrip_and_permissions() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.path().join("run/backend-endpoint.json");
        let info = sample(Path::new("/tmp/sqarvo.sock"));
        write_endpoint_file(&path, &info).unwrap();

        let decoded = read_endpoint_file(&path).unwrap();
        assert_eq!(decoded.transport, TransportKind::Unix);
        assert_eq!(decoded.socket_path.as_deref(), Some("/tmp/sqarvo.sock"));
        assert_eq!(decoded.token, info.token);
        assert_eq!(decoded.created_at, info.created_at);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn tcp_transcript_omits_socket_path() {
        let info = EndpointInfo {
            transport: TransportKind::Tcp,
            socket_path: None,
            host: Some("127.0.0.1".to_owned()),
            port: Some(49152),
            ..sample(Path::new("/tmp/x.sock"))
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("socket_path"));
        assert!(json.contains("\"transport\":\"tcp\""));
    }

    #[test]
    fn debug_redacts_endpoint_secrets_and_paths() {
        let marker = "private-ipc-debug-marker";
        let info = EndpointInfo {
            token: marker.to_owned(),
            ..sample(Path::new(marker))
        };
        assert!(!format!("{info:?}").contains(marker));
        assert!(format!("{info:?}").contains("<redacted>"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_preserves_unverified_lock_and_pending_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("endpoint.json");
        let lock = sibling(&path, ".sqarvo-lock");
        let pending = sibling(&path, PENDING_SUFFIX);

        // Inherited permissions do not qualify as an explicit private DACL.
        fs::write(&lock, b"unverified lock").unwrap();
        assert!(EndpointPublication::acquire(&path).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"unverified lock");

        fs::remove_file(&lock).unwrap();
        let mut publication = EndpointPublication::acquire(&path).unwrap();
        fs::write(&pending, b"unverified pending").unwrap();
        let info = sample(Path::new("/tmp/backend.sock"));
        assert!(publication.publish(&info).is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"unverified pending");
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_rejects_hard_linked_pending_and_preserves_linked_descriptor_on_exit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("endpoint.json");
        let pending = sibling(&path, PENDING_SUFFIX);
        let alias = root.path().join("alias");
        let info = sample(Path::new("/tmp/backend.sock"));
        let mut publication = EndpointPublication::acquire(&path).unwrap();

        create_private_file(&pending)
            .unwrap()
            .unwrap()
            .write_all(b"pending")
            .unwrap();
        fs::hard_link(&pending, &alias).unwrap();
        assert!(publication.publish(&info).is_err());
        assert_eq!(fs::read(&alias).unwrap(), b"pending");
        assert!(pending.exists());

        fs::remove_file(&alias).unwrap();
        publication.publish(&info).unwrap();
        fs::hard_link(&path, &alias).unwrap();
        drop(publication);
        assert!(path.exists());
        assert!(alias.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_removes_its_verified_publication_and_reuses_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("endpoint.json");
        let info = sample(Path::new("/tmp/backend.sock"));
        let mut publication = EndpointPublication::acquire(&path).unwrap();
        assert!(EndpointPublication::acquire(&path).is_err());
        publication.publish(&info).unwrap();
        assert!(read_endpoint_file(&path).is_ok());
        drop(publication);
        assert!(!path.exists());
        assert!(EndpointPublication::acquire(&path).is_ok());
    }

    #[test]
    fn corrupt_file_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("endpoint.json");
        create_private_file(&path)
            .unwrap()
            .unwrap()
            .write_all(b"{ not json")
            .unwrap();
        let error = read_endpoint_file(&path).unwrap_err();
        assert_eq!(error.code(), ErrorCode::CONFIG_INVALID);
    }
}
