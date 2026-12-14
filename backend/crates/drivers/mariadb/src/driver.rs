//! MariaDB 驱动：参数校验、连接测试与会话创建。

use std::time::Instant;

use async_trait::async_trait;
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, OptsBuilder};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::{
    Capabilities, ConnectionParams, ConnectionTestReport, DatabaseFlavor, Driver, DriverDescriptor,
    DriverId, DriverSession, Secret, Warning,
};

use crate::config::MariaDbConfig;
use crate::engine::Engine;
use crate::error::{connect_timeout, map_error};
use crate::session::MariaDbSession;

/// 驱动标识。
pub const DRIVER_ID: &str = "mariadb";

/// MySQL 驱动标识。
pub const MYSQL_DRIVER_ID: &str = "mysql";

/// 共享连接和会话实现的 MariaDB / MySQL 驱动。
#[derive(Debug)]
pub struct MariaDbDriver {
    descriptor: DriverDescriptor,
}

impl MariaDbDriver {
    /// 构造驱动。
    #[must_use]
    pub fn new() -> Self {
        Self::for_engine(Engine::MariaDb)
    }

    /// 构造以独立 `mysql` 身份注册的驱动（MySQL 8.0、8.4）。
    #[must_use]
    pub fn mysql() -> Self {
        Self::for_engine(Engine::MySql)
    }

    fn for_engine(engine: Engine) -> Self {
        let (min, max) = match engine {
            Engine::MariaDb => ("10.6", "11.4"),
            Engine::MySql => ("8.0", "8.4"),
        };
        Self {
            descriptor: DriverDescriptor {
                id: DriverId::new(engine.id()).expect("static driver identifier"),
                display_name: engine.name().to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                supported_databases: vec![DatabaseFlavor {
                    name: engine.id().to_owned(),
                    min_version: Some(min.to_owned()),
                    max_version: Some(max.to_owned()),
                }],
                capabilities: Capabilities {
                    // 显式事务在驱动层实现（会话内的 START TRANSACTION / COMMIT / ROLLBACK）；
                    // gRPC 接线由后续 Issue 负责。
                    transactions: true,
                    query_cancellation: true,
                    streaming_results: true,
                    // #188（ADR 0006 修订）：整段脚本直发、服务端切分，
                    // 按序急执行 + 内存缓冲 + 行数预算（见 `session.rs` `serve_script`）。
                    multiple_statements: true,
                    // v0.2.2（#83）：`GetDdl` 取 `SHOW CREATE TABLE/VIEW/SEQUENCE` 原文。
                    ddl_generation: true,
                    server_side_pagination: false,
                    // v0.2.2（#82）：`database` 映射为 catalog，目录层与跨库浏览已实现。
                    catalogs: true,
                    // MariaDB 没有独立的 schema 层级，不伪造。
                    schemas: false,
                    // 行编辑：`table_data()` 返回 provider，`supports_row_edits()`
                    // 为 true（#47）。
                    row_editing: true,
                    // 参数化：`execute_parameterized` 走同一条语句执行路径，
                    // 值由 `mysql_async` 绑定，不拼进 SQL 文本（#59）。
                    parameterized_statements: true,
                    // verify-ca 的契约语义是「只校链、不校名」，但上游 `mysql_async` 0.37.1
                    // 的 `with_danger_skip_domain_validation` 在 rustls 0.23 下失效，
                    // 因此本驱动把 verify-ca 归一化为 verify-full（多校一层主机名）。
                    // 只向更严方向退化，并通过这个能力位显式声明（ADR 0020）。
                    tls_verify_ca_chain_only: false,
                    // 表浏览的排序/筛选/精确总数（ADR 0022）：SQL 下推在 #111 落地，
                    // 排序/筛选/offset/计数都进 SQL（见 `table_data.rs` 模块文档）。
                    table_browse_sort_filter_total: true,
                    table_empty: true,
                    table_truncate: true,
                    // 库上下文（ADR 0030）：`SELECT DATABASE()` 读服务端真值，
                    // `use_catalog` 发 `USE` 切换（事务中拒绝）。
                    session_context: true,
                    session_catalog_switch: true,
                    metadata_functions: true,
                    metadata_procedures: true,
                    metadata_triggers: true,
                    schema_table_design: true,
                    schema_view_design: true,
                    schema_view_drop: false,
                },
            },
        }
    }

    fn config(&self, params: &ConnectionParams, secret: Option<&Secret>) -> Result<MariaDbConfig> {
        if params.driver_id != self.descriptor.id {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Connection parameters belong to a different driver",
            ));
        }
        MariaDbConfig::from_params(params, secret)
    }
}

impl Default for MariaDbDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Driver for MariaDbDriver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }

    async fn test_connection(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport> {
        let config = self.config(params, secret)?;
        let started = Instant::now();
        let (conn, version, warnings) = connect_conn(&config).await?;
        let _ = conn.disconnect().await;

        Ok(ConnectionTestReport {
            reachable: true,
            latency: started.elapsed(),
            server_version: Some(version),
            warnings,
        })
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>> {
        let config = self.config(params, secret)?;
        let session = MariaDbSession::connect(config).await?;
        Ok(Box::new(session))
    }

    async fn connect_ddl(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
        preview: bool,
    ) -> Result<Box<dyn DriverSession>> {
        let config = self.config(params, secret)?;
        if config.engine == Engine::MySql {
            // The old managed DDL entry point relies on a MariaDB-only DBA
            // deployment. MySQL structure changes use the schema session SPI.
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "MySQL requires a separately verified managed DDL policy",
            ));
        }
        let session = MariaDbSession::connect_ddl(config, preview).await?;
        Ok(Box::new(session))
    }
}

/// 建立连接，`Preferred` 模式下 TLS 握手失败时回退明文并返回告警。
pub(crate) async fn connect_conn(config: &MariaDbConfig) -> Result<(Conn, String, Vec<Warning>)> {
    let (mut conn, warnings) = open_connection(config).await?;
    let version: Option<String> =
        tokio::time::timeout(config.connect_timeout, conn.query_first("SELECT VERSION()"))
            .await
            .map_err(|_| connect_timeout())?
            .map_err(|error| map_error(error, "Failed to identify the database server"))?;
    let version = version
        .filter(|version| config.engine.accepts(version, conn.server_version()))
        .ok_or_else(|| {
            Error::failed_precondition(
                ErrorCode::from_static("driver.server_mismatch"),
                match config.engine {
                    Engine::MariaDb => "The endpoint did not identify as MariaDB",
                    Engine::MySql => "The endpoint did not identify as MySQL 8.0 or 8.4",
                },
            )
        })?;
    Ok((conn, version, warnings))
}

async fn open_connection(config: &MariaDbConfig) -> Result<(Conn, Vec<Warning>)> {
    match tokio::time::timeout(config.connect_timeout, Conn::new(config.opts.clone())).await {
        Err(_) => Err(connect_timeout()),
        Ok(Ok(conn)) => Ok((conn, Vec::new())),
        Ok(Err(error)) => {
            if !config.tls_fallback_allowed || config.opts.ssl_opts().is_none() {
                return Err(map_error(error, "Failed to connect to the database"));
            }
            let failure = map_error(error, "Failed to connect to the database");
            tracing::warn!(
                code = %failure.code(),
                "The TLS handshake failed. The preferred TLS mode fell back to an unencrypted connection"
            );
            let plaintext: Opts = OptsBuilder::from_opts(config.opts.clone())
                .ssl_opts(None)
                .into();
            match tokio::time::timeout(config.connect_timeout, Conn::new(plaintext)).await {
                Err(_) => Err(connect_timeout()),
                Ok(Ok(conn)) => Ok((
                    conn,
                    vec![Warning {
                        code: "mariadb.tls_fallback".to_owned(),
                        message: "TLS is unavailable. The preferred TLS mode fell back to an unencrypted connection".to_owned(),
                    }],
                )),
                Ok(Err(fallback_error)) => Err(map_error(fallback_error, "Failed to connect to the database")),
            }
        }
    }
}
