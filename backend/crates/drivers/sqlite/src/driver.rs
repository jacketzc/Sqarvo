//! SQLite 驱动：参数校验、连接测试与会话创建。

use std::path::Path;
use std::time::Instant;

use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{
    Capabilities, ConnectionParams, ConnectionTestReport, DatabaseFlavor, Driver, DriverDescriptor,
    DriverId, DriverSession, Secret, TlsMode,
};

use crate::error::{map_open_error, map_sqlite_error};
use crate::file_identity::FileIdentity;
use crate::session::{SqliteSession, open_connection, open_existing_connection};

/// 驱动标识。
pub const DRIVER_ID: &str = "sqlite";

/// SQLite 驱动。
#[derive(Debug)]
pub struct SqliteDriver {
    descriptor: DriverDescriptor,
}

impl SqliteDriver {
    /// 构造驱动。
    #[must_use]
    pub fn new() -> Self {
        Self {
            descriptor: DriverDescriptor {
                id: DriverId::new(DRIVER_ID).expect("sqlite is a valid driver identifier"),
                display_name: "SQLite".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                supported_databases: vec![DatabaseFlavor {
                    name: "sqlite".to_owned(),
                    min_version: Some("3.35.0".to_owned()),
                    max_version: None,
                }],
                capabilities: Capabilities {
                    // 显式事务：BEGIN IMMEDIATE/DEFERRED + COMMIT/ROLLBACK，
                    // 由会话线程持有唯一打开的事务（ADR 0017 §3、#42）。
                    transactions: true,
                    query_cancellation: true,
                    streaming_results: true,
                    // 多语句脚本：引擎切分 + 顺序急执行 + 结果集缓冲（ADR 0006 修订，#187）。
                    multiple_statements: true,
                    // v0.2.2（#83）：`GetDdl` 取 `sqlite_master.sql` 原文（表/视图/索引/触发器）。
                    ddl_generation: true,
                    server_side_pagination: false,
                    // v0.2.2（#82）：catalog 层可浏览。SQLite 的 catalog 就是 database：
                    // `main` / `temp` / 本连接 `ATTACH` 进来的库（见 docs/database/sqlite.md）。
                    catalogs: true,
                    // SQLite 没有独立的 schema 层级，不伪造。
                    schemas: false,
                    // 行编辑：`table_data()` 返回 provider，`supports_row_edits()`
                    // 为 true（#47）。
                    row_editing: true,
                    // 参数化：`execute_parameterized` 走同一条语句执行路径，
                    // 值经 `rusqlite` 绑定，不拼进 SQL 文本（#59）。
                    parameterized_statements: true,
                    // 文件型驱动没有 TLS：TLS 档位一律不呈现，也不声明「只校链」能力。
                    tls_verify_ca_chain_only: false,
                    // 表浏览的排序/筛选/精确总数（ADR 0022）：#110 已把 ORDER BY /
                    // WHERE / OFFSET / COUNT(*) 下推到 SQL（见 `table_data.rs`），
                    // 与 `TableDataProvider::supports_browse_sort_filter_total` 一致。
                    table_browse_sort_filter_total: true,
                    table_empty: true,
                    table_truncate: false,
                    // 库上下文（ADR 0030）：catalog 恒为 `main`（文件型驱动只有一个主库），
                    // 没有「切当前库」这个概念——`main` / `temp` / ATTACH 是 catalog 列表。
                    session_context: true,
                    session_catalog_switch: false,
                    metadata_functions: false,
                    metadata_procedures: false,
                    metadata_triggers: true,
                    schema_table_design: true,
                    schema_view_design: true,
                    schema_view_drop: true,
                },
            },
        }
    }
}

impl Default for SqliteDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Driver for SqliteDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        params: &ConnectionParams,
        _secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        let config = SqliteConfig::from_params(params)?;
        let started = Instant::now();
        let path = config.path.clone();
        let read_only = config.read_only;

        let server_version = tokio::task::spawn_blocking(move || {
            if let Some(identity) = config.file_identity
                && !Path::new(&path).is_absolute()
            {
                if path.starts_with("file:") {
                    // SQLite handles URI path escaping, options and the backend CWD.
                    // Do not read the schema or request permission to create.
                    let connection = Connection::open_with_flags(
                        Path::new(identity_probe_uri(&path)?.as_ref()),
                        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI,
                    )
                    .map_err(map_open_error)?;
                    // SQLite reports an empty main filename for an in-memory or
                    // temporary database. Neither can match the selected disk file.
                    if connection.path() == Some("") {
                        return Err(crate::file_identity::file_changed());
                    }
                    identity.verify_connection(&connection)?;
                } else {
                    identity.verify_path_metadata(Path::new(&path))?;
                }
                return Ok(rusqlite::version().to_owned());
            }
            let connection = if config.existing_only {
                open_existing_connection(&path, read_only, config.file_identity)?
            } else {
                open_connection(&path, read_only)?
            };
            let version: String = connection
                .query_row("SELECT sqlite_version()", [], |row| row.get(0))
                .map_err(|error| map_sqlite_error(error, "Failed to read SQLite version"))?;
            Ok::<_, Error>(version)
        })
        .await
        .map_err(|error| Error::internal("The connection test task failed").with_source(error))??;

        Ok(ConnectionTestReport {
            reachable: true,
            latency: started.elapsed(),
            server_version: Some(server_version),
            warnings: Vec::new(),
        })
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        _secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        let config = SqliteConfig::from_params(params)?;
        config.require_literal_selected_path()?;
        let session = if let Some(identity) = config.file_identity {
            SqliteSession::connect_selected(config.path, config.read_only, identity).await?
        } else if config.existing_only {
            SqliteSession::connect_existing(config.path, config.read_only).await?
        } else {
            SqliteSession::connect(config.path, config.read_only).await?
        };
        Ok(Box::new(session))
    }

    async fn connect_ddl(
        &self,
        params: &ConnectionParams,
        _secret: Option<&Secret>,
        preview: bool,
    ) -> Result<Box<dyn DriverSession>> {
        if rusqlite::version_number() < 3_037_000 {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "Controlled DDL requires SQLite 3.37 or an updated version",
            ));
        }
        let config = SqliteConfig::from_params(params)?;
        config.require_literal_selected_path()?;
        if config.path == ":memory:" || config.path.starts_with("file:") {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "DDL is supported only on existing regular SQLite files",
            ));
        }
        if config.read_only && !preview {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "DDL cannot be executed on a read-only SQLite file",
            ));
        }
        let session = if let Some(identity) = config.file_identity {
            SqliteSession::connect_selected(config.path, preview, identity).await?
        } else {
            SqliteSession::connect_existing(config.path, preview).await?
        };
        Ok(Box::new(session))
    }
}

/// 归一化后的 SQLite 连接参数。
#[derive(Clone)]
struct SqliteConfig {
    path: String,
    read_only: bool,
    existing_only: bool,
    file_identity: Option<FileIdentity>,
}

impl SqliteConfig {
    fn require_literal_selected_path(&self) -> Result<()> {
        if self.file_identity.is_some() && !Path::new(&self.path).is_absolute() {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "A selected SQLite file requires an absolute file path",
            ));
        }
        Ok(())
    }

    fn from_params(params: &ConnectionParams) -> Result<Self> {
        params.validate()?;
        if params.driver_id.as_str() != DRIVER_ID {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "This driver accepts only sqlite connection parameters",
            ));
        }
        if params.port != 0 {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "SQLite uses local files and does not support ports",
            ));
        }
        if params.database.is_some() {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "SQLite uses host as a database file path and database field is not supported",
            ));
        }
        if params.username.is_some() || params.credential_ref.is_some() {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "SQLite does not support a username or password",
            ));
        }
        if !matches!(params.tls, TlsMode::Unspecified | TlsMode::Disabled)
            || params.tls_server_name.is_some()
        {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "SQLite is a local file database that does not support TLS",
            ));
        }

        let mut read_only = false;
        let mut existing_only = false;
        let mut file_identity = None;
        for (key, value) in &params.properties {
            match key.as_str() {
                "read_only" => read_only = parse_bool(key, value)?,
                "existing_only" => existing_only = parse_bool(key, value)?,
                "file_identity" => {
                    file_identity = Some(FileIdentity::parse(value).ok_or_else(|| {
                        Error::invalid_argument(
                            ErrorCode::CONFIG_INVALID,
                            "Invalid SQLite file identity",
                        )
                    })?);
                }
                _ => {
                    return Err(Error::invalid_argument(
                        ErrorCode::CONFIG_INVALID,
                        "Unsupported SQLite connection parameter. Allowed: read_only, existing_only, file_identity",
                    ));
                }
            }
        }

        let path = params.host.trim().to_owned();
        if read_only && path == ":memory:" {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Memory database does not support read-only mode",
            ));
        }

        if file_identity.is_some() && !existing_only {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "A SQLite file identity requires existing-only mode",
            ));
        }
        if existing_only
            && !Path::new(&path).is_absolute()
            && (file_identity.is_none() || path == ":memory:")
        {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Opening an existing SQLite file requires an absolute path",
            ));
        }

        Ok(Self {
            path,
            read_only,
            existing_only,
            file_identity,
        })
    }
}

fn parse_bool(key: &str, value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            format!("{key} must be true, false, 1, or 0"),
        )),
    }
}

/// Use no-create access and the verified VFS for a comparison only.
fn identity_probe_uri(path: &str) -> Result<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;

    let (uri, fragment) = path.split_once('#').unwrap_or((path, ""));
    let Some((filename, options)) = uri
        .split_once('?')
        .filter(|(name, _)| name.starts_with("file:"))
    else {
        return Ok(Cow::Borrowed(path));
    };
    let mut options: Vec<_> = options.split('&').collect();
    let mut changed = false;
    // The bundled unix-none and unix implementations share unixFullPathname
    // and unixOpen for the main file. Their locking methods differ. Only the
    // comparison uses unix; the saved connection must keep its own VFS.
    if let Some(option) = options.iter_mut().rev().find(|option| {
        let (key, _) = option.split_once('=').unwrap_or((option, ""));
        decode_sqlite_uri_option(key) == b"vfs"
    }) {
        let (_, value) = option.split_once('=').unwrap_or((option, ""));
        match decode_sqlite_uri_option(value).as_slice() {
            b"unix" => {}
            b"unix-none" => {
                *option = "vfs=unix";
                changed = true;
            }
            _ => return Err(crate::file_identity::identity_unavailable()),
        }
    }
    let mut other_mode = false;
    for option in &mut options {
        let (key, value) = option.split_once('=').unwrap_or((option, ""));
        if decode_sqlite_uri_option(key) != b"mode" {
            continue;
        }
        if decode_sqlite_uri_option(value) == b"rwc" {
            // SQLite rejects an upgrade from a preceding lower access mode.
            if other_mode {
                return Err(crate::file_identity::identity_unavailable());
            }
            *option = "mode=rw";
            changed = true;
        } else {
            other_mode = true;
        }
    }
    if !changed {
        return Ok(Cow::Borrowed(path));
    }
    let mut probe = format!("{filename}?{}", options.join("&"));
    if path.contains('#') {
        probe.push('#');
        probe.push_str(fragment);
    }
    Ok(Cow::Owned(probe))
}

// SQLite decodes %HH but treats '+' literally. A decoded NUL ends this token.
fn decode_sqlite_uri_option(token: &str) -> Vec<u8> {
    let mut source = token.as_bytes();
    let mut decoded = Vec::with_capacity(source.len());
    while let Some((&first, rest)) = source.split_first() {
        if first == b'%'
            && let Some(hex) = rest.get(..2)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
            && hex.bytes().all(|digit| digit.is_ascii_hexdigit())
        {
            if byte == 0 {
                break;
            }
            decoded.push(byte);
            source = &rest[2..];
        } else {
            decoded.push(first);
            source = rest;
        }
    }
    decoded
}
