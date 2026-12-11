//! 连接参数校验与 `mysql_async` 选项构造（TLS 模式映射见 ADR 0011）。

use std::path::PathBuf;
use std::time::Duration;

use mysql_async::{ClientIdentity, Opts, OptsBuilder, SslOpts};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{ConnectionParams, Secret, TlsMode};

use crate::engine::Engine;

/// 默认连接超时。
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 允许的连接超时上限。
const MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
/// 允许的连接超时下限。
const MIN_CONNECT_TIMEOUT: Duration = Duration::from_millis(100);

/// `properties` 允许的键。
const PROP_SSL_CA: &str = "ssl_ca";
const PROP_SSL_CERT: &str = "ssl_cert";
const PROP_SSL_KEY: &str = "ssl_key";
const PROP_CONNECT_TIMEOUT_MS: &str = "connect_timeout_ms";

/// 归一化后的连接配置。
#[derive(Clone)]
pub(crate) struct MariaDbConfig {
    pub(crate) engine: Engine,
    /// 已构造好的驱动选项（含密码）。
    pub(crate) opts: Opts,
    /// 建连超时。
    pub(crate) connect_timeout: Duration,
    /// TLS 模式；`Preferred` 需要「先 TLS，失败再回退明文」。
    pub(crate) tls: TlsMode,
    /// 回退到明文时产生的告警（仅 `Preferred`）。
    pub(crate) tls_fallback_allowed: bool,
}

impl std::fmt::Debug for MariaDbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Opts 含密码，绝不打印内容。
        f.debug_struct("MariaDbConfig")
            .field("tls", &self.tls)
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}

impl MariaDbConfig {
    /// 校验并构造配置。
    pub(crate) fn from_params(params: &ConnectionParams, secret: Option<&Secret>) -> Result<Self> {
        params.validate()?;
        let engine = match params.driver_id.as_str() {
            crate::driver::DRIVER_ID => Engine::MariaDb,
            crate::driver::MYSQL_DRIVER_ID => Engine::MySql,
            _ => return Err(config_error("Unsupported MySQL-protocol driver identity")),
        };
        if params.port == 0 {
            return Err(config_error("A database connection requires a port"));
        }
        let Some(username) = params.username.as_deref().map(str::trim) else {
            return Err(config_error("A database connection requires a username"));
        };
        if username.is_empty() {
            return Err(config_error("Database username cannot be empty"));
        }
        let database = params.database.as_deref().filter(|name| !name.is_empty());

        let mut ssl_ca = None;
        let mut ssl_cert = None;
        let mut ssl_key = None;
        let mut connect_timeout = DEFAULT_CONNECT_TIMEOUT;
        for (key, value) in &params.properties {
            match key.as_str() {
                PROP_SSL_CA => ssl_ca = Some(require_existing_path(value, PROP_SSL_CA)?),
                PROP_SSL_CERT => ssl_cert = Some(require_existing_path(value, PROP_SSL_CERT)?),
                PROP_SSL_KEY => ssl_key = Some(require_existing_path(value, PROP_SSL_KEY)?),
                PROP_CONNECT_TIMEOUT_MS => {
                    connect_timeout = parse_timeout(value)?;
                }
                _ => {
                    return Err(config_error(
                        "Unsupported connection parameter. Allowed: ssl_ca, ssl_cert, ssl_key, and connect_timeout_ms",
                    ));
                }
            }
        }
        if ssl_cert.is_some() != ssl_key.is_some() {
            return Err(config_error(
                "Client certificate and private key must be provided simultaneously",
            ));
        }
        if params.tls == TlsMode::Disabled && (ssl_ca.is_some() || ssl_cert.is_some()) {
            return Err(config_error(
                "Certificate parameters cannot be supplied when TLS is disabled",
            ));
        }
        if params.tls_server_name.is_some() && params.tls == TlsMode::Disabled {
            return Err(config_error(
                "TLS hostname cannot be specified when TLS is disabled",
            ));
        }

        let ssl_opts = build_ssl_opts(params, engine, ssl_ca.as_ref(), ssl_cert, ssl_key);
        let tls_fallback_allowed = engine == Engine::MariaDb
            && matches!(params.tls, TlsMode::Unspecified | TlsMode::Preferred);

        let mut builder = OptsBuilder::default()
            .ip_or_hostname(params.host.trim())
            .tcp_port(params.port)
            .user(Some(username))
            // 密码只在这里出现一次；Opts 的 Debug 不打印内容。
            .pass(Some(secret.map(Secret::expose).unwrap_or_default()))
            .db_name(database)
            // `CLIENT_FOUND_ROWS`：`UPDATE`/`DELETE` 的报告行数按**匹配**行计，
            // 与 SQLite 的 `sqlite3_changes` 语义一致。表行编辑必须靠它区分
            // 「目标行不存在（0 行）」与「改了但值相同（1 行）」——否则一次
            // 无害的空更新会被误报成行已删除（ADR 0017）。
            .client_found_rows(true)
            // 连接参数里的 host 始终按主机名处理：不尝试本地 unix socket。
            .prefer_socket(false);
        if let Some(ssl_opts) = ssl_opts {
            builder = builder.ssl_opts(ssl_opts);
        }

        Ok(Self {
            engine,
            opts: Opts::from(builder),
            connect_timeout,
            tls: params.tls,
            tls_fallback_allowed,
        })
    }
}

fn build_ssl_opts(
    params: &ConnectionParams,
    engine: Engine,
    ssl_ca: Option<&PathBuf>,
    ssl_cert: Option<PathBuf>,
    ssl_key: Option<PathBuf>,
) -> Option<SslOpts> {
    let mut ssl_opts = match params.tls {
        TlsMode::Disabled => return None,
        // `prefer` / 未指定：先尝试 TLS，不校验证书（与 MySQL 客户端 PREFERRED 语义一致），
        // 握手失败时由连接逻辑回退明文并给出告警。
        TlsMode::Unspecified | TlsMode::Preferred | TlsMode::Required
            if engine == Engine::MySql
                && (ssl_ca.is_some() || params.tls_server_name.is_some()) =>
        {
            SslOpts::default()
        }
        TlsMode::Unspecified | TlsMode::Preferred | TlsMode::Required => {
            SslOpts::default().with_danger_accept_invalid_certs(true)
        }
        // `verify-ca` 的契约语义是「只校链、不校名」；上游 `mysql_async` 0.37.1 的
        // `with_danger_skip_domain_validation` 在 rustls 0.23 下失效（它靠错误字符串
        // 匹配 `NotValidForName`，而 rustls 的 Display 文案里没有这个字面量），所以这里
        // 把 `verify-ca` 归一化为 `verify-full`：多校一层主机名，只向更严方向退化。
        // 退化通过能力位 `tls_verify_ca_chain_only = false` 与前端标注显式声明（ADR 0020）。
        TlsMode::VerifyCa | TlsMode::VerifyFull => SslOpts::default(),
    };

    if let Some(ca) = ssl_ca {
        ssl_opts = ssl_opts.with_root_certs(vec![ca.clone().into()]);
    }
    if let (Some(cert), Some(key)) = (ssl_cert, ssl_key) {
        ssl_opts =
            ssl_opts.with_client_identity(Some(ClientIdentity::new(cert.into(), key.into())));
    }
    if let Some(server_name) = params
        .tls_server_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        ssl_opts = ssl_opts.with_danger_tls_hostname_override(Some(server_name.to_owned()));
    }
    Some(ssl_opts)
}

fn require_existing_path(value: &str, key: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value.trim());
    if !path.is_file() {
        return Err(config_error(format!(
            "The file specified by {key} does not exist"
        )));
    }
    Ok(path)
}

fn parse_timeout(value: &str) -> Result<Duration> {
    let millis: u64 = value.trim().parse().map_err(|_| {
        config_error("connect_timeout_ms must be an integer number of milliseconds")
    })?;
    let timeout = Duration::from_millis(millis);
    if !(MIN_CONNECT_TIMEOUT..=MAX_CONNECT_TIMEOUT).contains(&timeout) {
        return Err(config_error(
            "connect_timeout_ms must be between 100 and 300000 milliseconds",
        ));
    }
    Ok(timeout)
}

fn config_error(message: impl Into<String>) -> Error {
    Error::invalid_argument(ErrorCode::CONFIG_INVALID, message)
}
