//! gRPC 连接档案仓库与 GTK 展示模型。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::backend::client::BackendClient;
use crate::backend::connection::{ConnectionDraft, ConnectionFailure, DriverFamily, TlsMode};
use crate::proto::common::v1::Empty;
use crate::proto::services::v1::{
    ConnectionParams, ConnectionProfile, DeleteProfileRequest, SaveProfileRequest,
    TlsMode as ProtoTlsMode,
};

const PROFILE_TIMEOUT: Duration = Duration::from_secs(5);

/// 文件型驱动 ID。
pub const SQLITE_DRIVER_ID: &str = "sqlite";

/// 已保存的连接在 GTK 中的表示。凭据只有系统凭据库引用。
#[derive(Default, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    /// 共享档案的稳定标识。
    pub profile_id: String,
    /// 保存、删除使用的档案修订。
    pub revision: u64,
    /// 共享档案名称。
    pub name: String,
    /// 可选 GUI 别名。
    pub alias: String,
    /// 驱动 ID。
    pub driver: String,
    /// 主机或本地 socket。
    pub host: String,
    /// 端口。
    pub port: u16,
    /// 初始数据库。
    pub database: String,
    /// 数据库用户名。
    pub username: String,
    /// 文件型驱动的路径。
    pub file_path: String,
    /// 文件型连接的只读模式。
    pub read_only: bool,
    /// 保存的 TLS 模式。
    pub tls_mode: String,
    /// 系统凭据库引用。
    pub credential_ref: String,
    /// TLS 校验主机名。
    pub tls_server_name: String,
    /// 驱动附加参数。
    pub properties: HashMap<String, String>,
    /// 服务端提供的上次使用时间。
    pub last_used: Option<String>,
}

impl fmt::Debug for SavedConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedConnection")
            .field("driver", &DriverFamily::for_id(&self.driver))
            .field("revision", &self.revision)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

impl SavedConnection {
    /// 转换已验证的 gRPC 响应。任何异常响应走档案错误态。
    fn from_profile(profile: ConnectionProfile) -> Result<Self, ConnectionFailure> {
        let params = profile.params.ok_or_else(invalid_response)?;
        let port = u16::try_from(params.port).map_err(|_| invalid_response())?;
        let tls_mode =
            match ProtoTlsMode::try_from(params.tls_mode).map_err(|_| invalid_response())? {
                ProtoTlsMode::Unspecified => "unspecified",
                ProtoTlsMode::Disabled => "disabled",
                ProtoTlsMode::Preferred => "preferred",
                ProtoTlsMode::Required => "required",
                ProtoTlsMode::VerifyCa => "verify-ca",
                ProtoTlsMode::VerifyFull => "verify-full",
            };
        if profile.profile_id.is_empty() || profile.revision == 0 {
            return Err(invalid_response());
        }
        let file_path = if params.driver_id == SQLITE_DRIVER_ID {
            if !profile.file_path.is_empty() && profile.file_path != params.host {
                return Err(invalid_response());
            }
            params.host.clone()
        } else {
            profile.file_path
        };
        let read_only = params.properties.get("read_only").is_some_and(|value| {
            matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1")
        });
        Ok(Self {
            profile_id: profile.profile_id,
            revision: profile.revision,
            name: profile.name,
            alias: profile.display_name.unwrap_or_default(),
            driver: params.driver_id,
            host: params.host,
            port,
            database: params.database,
            username: params.username,
            file_path,
            read_only,
            tls_mode: tls_mode.to_owned(),
            credential_ref: params.credential_ref,
            tls_server_name: params.tls_server_name,
            properties: params.properties,
            last_used: profile.last_used,
        })
    }

    /// 共享档案的标识用于对象树，编辑名称或目标不会改变它。
    pub fn key(&self) -> String {
        self.profile_id.clone()
    }

    /// 连接参数直接来自档案。保留表单中没有编辑入口的属性。
    pub fn params(&self) -> ConnectionParams {
        let tls_mode = if self.tls_mode == "unspecified" {
            ProtoTlsMode::Unspecified
        } else {
            TlsMode::from_config_value(&self.tls_mode)
                .unwrap_or_default()
                .to_proto()
        };
        let mut properties = self.properties.clone();
        if self.driver == SQLITE_DRIVER_ID {
            properties
                .entry("read_only".to_owned())
                .or_insert_with(|| self.read_only.to_string());
        }
        let host = if self.driver == SQLITE_DRIVER_ID && self.host.is_empty() {
            self.file_path.clone()
        } else {
            self.host.clone()
        };
        ConnectionParams {
            driver_id: self.driver.clone(),
            host,
            port: self.port.into(),
            database: self.database.clone(),
            username: self.username.clone(),
            credential_ref: self.credential_ref.clone(),
            tls_mode: tls_mode as i32,
            tls_server_name: self.tls_server_name.clone(),
            properties,
        }
    }

    /// 文件型驱动的库路径。
    pub fn file_target(&self) -> Option<&str> {
        (self.driver == SQLITE_DRIVER_ID && !self.file_path.is_empty())
            .then_some(self.file_path.as_str())
    }

    /// Shared base name for tree rows, selectors and workspace titles.
    pub fn display_label(&self) -> String {
        let alias = self.alias.trim();
        if !alias.is_empty() && safe_display_label(alias) {
            return alias.to_owned();
        }
        if self.driver == SQLITE_DRIVER_ID && self.file_path == ":memory:" {
            return crate::l10n::t("object_tree.connection_memory").to_owned();
        }
        if let Some(path) = self
            .file_target()
            .or_else(|| self.host.starts_with('/').then_some(self.host.as_str()))
            && let Some(name) = Path::new(path).file_name().and_then(|name| name.to_str())
            && safe_display_label(name)
        {
            return name.to_owned();
        }
        self.server_label()
            .unwrap_or_else(|| crate::l10n::t("object_tree.connection_unnamed").to_owned())
    }

    fn server_label(&self) -> Option<String> {
        let host = self.host.trim();
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_:[]%".contains(c))
        {
            return None;
        }
        if self.port == 0 {
            return Some(host.to_owned());
        }
        if host.contains(':') && !host.starts_with('[') {
            Some(format!("[{host}]:{}", self.port))
        } else {
            Some(format!("{host}:{}", self.port))
        }
    }

    /// Safe endpoint details for tooltips and confirmation dialogs.
    pub fn target_label(&self) -> String {
        if self.file_target() == Some(":memory:") {
            return crate::l10n::t("object_tree.connection_memory").to_owned();
        }
        self.file_target()
            .or_else(|| self.host.starts_with('/').then_some(self.host.as_str()))
            .filter(|path| safe_display_label(path))
            .map(str::to_owned)
            .or_else(|| self.server_label())
            .unwrap_or_default()
    }

    /// A concise endpoint qualifier for duplicate base names.
    pub fn short_target_label(&self) -> Option<String> {
        let target = self.target_label();
        if target.starts_with('/') || self.file_target().is_some_and(|path| path != ":memory:") {
            let path = Path::new(&target);
            let file = path.file_name()?.to_str()?;
            let parent = path.parent()?.file_name()?.to_str()?;
            Some(format!("{parent}/{file}"))
        } else {
            (!target.is_empty()).then_some(target)
        }
    }
}

pub(crate) fn safe_display_label(label: &str) -> bool {
    let lowercase = label.to_ascii_lowercase();
    !label.chars().any(char::is_control)
        && !["://", "password=", "token=", "credential_ref="]
            .iter()
            .any(|pattern| lowercase.contains(pattern))
}

fn invalid_response() -> ConnectionFailure {
    ConnectionFailure::Other {
        code: "profile.invalid".to_owned(),
        message: crate::l10n::t("dialogs.profile_invalid_response").to_owned(),
    }
}

/// 从后端加载当前共享档案。
pub async fn list_profiles(
    client: &BackendClient,
) -> Result<Vec<SavedConnection>, ConnectionFailure> {
    let mut service = client
        .profile_service()
        .map_err(|error| ConnectionFailure::transport(&error))?;
    let response = tokio::time::timeout(PROFILE_TIMEOUT, service.list_profiles(Empty {}))
        .await
        .map_err(|_| ConnectionFailure::timeout("ListProfiles", PROFILE_TIMEOUT))?
        .map_err(|status| ConnectionFailure::from_status(&status))?;
    response
        .into_inner()
        .profiles
        .into_iter()
        .map(SavedConnection::from_profile)
        .collect()
}

/// 保存新档案或使用编辑时读到的 revision 更新已有档案。
pub async fn save_profile(
    client: &BackendClient,
    draft: &ConnectionDraft,
    reference: &str,
) -> Result<SavedConnection, ConnectionFailure> {
    let mut service = client
        .profile_service()
        .map_err(|error| ConnectionFailure::transport(&error))?;
    let response = tokio::time::timeout(
        PROFILE_TIMEOUT,
        service.save_profile(save_request(draft, reference)),
    )
    .await
    .map_err(|_| ConnectionFailure::timeout("SaveProfile", PROFILE_TIMEOUT))?
    .map_err(|status| ConnectionFailure::from_status(&status))?;
    SavedConnection::from_profile(response.into_inner())
}

fn save_request(draft: &ConnectionDraft, reference: &str) -> SaveProfileRequest {
    let previous = draft.existing_profile.as_ref();
    let expected_revision = previous.map(|saved| saved.revision);
    let alias = draft.alias.trim();
    let profile = ConnectionProfile {
        profile_id: previous.map_or_else(String::new, |saved| saved.profile_id.clone()),
        revision: expected_revision.unwrap_or_default(),
        name: if alias.is_empty() {
            draft.name.clone()
        } else {
            alias.to_owned()
        },
        params: Some(draft.params(reference)),
        file_path: draft.file_path.clone(),
        display_name: (!alias.is_empty()).then(|| alias.to_owned()),
        last_used: previous.and_then(|saved| saved.last_used.clone()),
    };
    SaveProfileRequest {
        profile: Some(profile),
        expected_revision,
        allow_duplicate_target: true,
    }
}

/// 删除以用户确认时的档案 revision 为条件。
pub async fn delete_profile(
    client: &BackendClient,
    profile_id: String,
    expected_revision: u64,
) -> Result<(), ConnectionFailure> {
    let mut service = client
        .profile_service()
        .map_err(|error| ConnectionFailure::transport(&error))?;
    tokio::time::timeout(
        PROFILE_TIMEOUT,
        service.delete_profile(DeleteProfileRequest {
            profile_id,
            expected_revision,
        }),
    )
    .await
    .map_err(|_| ConnectionFailure::timeout("DeleteProfile", PROFILE_TIMEOUT))?
    .map_err(|status| ConnectionFailure::from_status(&status))?;
    Ok(())
}

/// 窗口偏好目录。连接档案仅通过上面的 gRPC API 访问。
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or(ConfigError)?;
    Ok(base.join("sqarvo").join("Sqarvo"))
}

/// 无法定位窗口偏好目录。
#[derive(Debug)]
pub struct ConfigError;

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(crate::l10n::t("dialogs.cfg_dir_unknown"))
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_keeps_the_read_revision_and_unexposed_driver_options() {
        let saved = SavedConnection::from_profile(ConnectionProfile {
            profile_id: "991cd063-94a2-47e0-8cd2-043b0a53706c".to_owned(),
            revision: 5,
            name: "inventory".to_owned(),
            params: Some(ConnectionParams {
                driver_id: "mariadb".to_owned(),
                host: "local.example.test".to_owned(),
                port: 3306,
                tls_mode: ProtoTlsMode::VerifyFull as i32,
                tls_server_name: "db.example.test".to_owned(),
                properties: HashMap::from([("ssl_ca".to_owned(), "ca.pem".to_owned())]),
                ..ConnectionParams::default()
            }),
            last_used: Some("2026-11-18T00:00:00Z".to_owned()),
            ..ConnectionProfile::default()
        })
        .unwrap();
        assert_eq!(saved.params().tls_server_name, "db.example.test");
        let profile_id = saved.profile_id.clone();
        let draft = ConnectionDraft {
            existing_profile: Some(saved),
            name: "inventory".to_owned(),
            alias: "New name".to_owned(),
            driver_id: "mariadb".to_owned(),
            host: "new.example.test".to_owned(),
            port: 3306,
            database: "demo".to_owned(),
            username: "demo".to_owned(),
            tls_mode: TlsMode::VerifyFull,
            file_path: String::new(),
            read_only: false,
            existing_only: false,
            file_identity: None,
            credential_ref: None,
            password: String::new(),
        };
        let request = save_request(&draft, "sqarvo:conn/991cd063-94a2-47e0-8cd2-043b0a53706c");
        assert_eq!(request.expected_revision, Some(5));
        assert!(request.allow_duplicate_target);
        let profile = request.profile.unwrap();
        assert_eq!(profile.profile_id, profile_id);
        assert_eq!(profile.name, "New name");
        assert_eq!(profile.last_used.as_deref(), Some("2026-11-18T00:00:00Z"));
        let params = profile.params.unwrap();
        assert_eq!(params.host, "new.example.test");
        assert_eq!(params.tls_server_name, "db.example.test");
        assert_eq!(params.properties["ssl_ca"], "ca.pem");
        assert_eq!(params.tls_mode, ProtoTlsMode::VerifyFull as i32);
    }

    #[test]
    fn sqlite_preserves_the_driver_path_and_read_only_setting() {
        let connection = SavedConnection::from_profile(ConnectionProfile {
            profile_id: "d7e96a1b-7eb0-4944-9791-57b730624920".to_owned(),
            revision: 1,
            name: "inventory".to_owned(),
            params: Some(ConnectionParams {
                driver_id: "sqlite".to_owned(),
                host: "/tmp/inventory.sqlite".to_owned(),
                properties: HashMap::from([("read_only".to_owned(), "1".to_owned())]),
                ..ConnectionParams::default()
            }),
            ..ConnectionProfile::default()
        })
        .unwrap();
        assert!(connection.read_only);
        assert_eq!(connection.file_target(), Some("/tmp/inventory.sqlite"));
        assert_eq!(connection.params().properties["read_only"], "1");
        assert_eq!(
            connection.params().tls_mode,
            ProtoTlsMode::Unspecified as i32
        );
    }
}
