//! gRPC 服务实现。
//!
//! 每个服务实现只做三件事：
//!
//! 1. 把 Protobuf 消息转换为领域类型；
//! 2. 调用通用业务层；
//! 3. 把领域错误映射为 gRPC 状态。
//!
//! 业务规则不写在这里，也不写在前端。

pub mod connection;
pub mod credential;
pub mod mapping;
pub mod mcp_server;
pub mod metadata;
pub mod profile;
pub mod query;
pub mod schema;
pub mod system;
pub mod table_data;
pub mod transaction;

use std::sync::Arc;

use sqarvo_connection::{RowChangeBatches, SessionManager};
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::{CredentialStore, ProfileStore};
use sqarvo_query_engine::QueryRegistry;

pub use connection::ConnectionServiceImpl;
pub use credential::CredentialServiceImpl;
pub use metadata::MetadataServiceImpl;
pub use profile::ConnectionProfileServiceImpl;
pub use query::QueryServiceImpl;
pub use schema::SchemaServiceImpl;
pub use system::SystemServiceImpl;
pub use table_data::TableDataServiceImpl;
pub use transaction::TransactionServiceImpl;

/// 需要挂载到 gRPC 服务器上的服务集合。
pub struct Services {
    /// 系统域。
    pub system: SystemServiceImpl,
    /// 连接域。
    pub connection: ConnectionServiceImpl,
    /// 凭据域。
    pub credential: CredentialServiceImpl,
    /// 共享连接档案与 MCP 访问策略。
    pub profile: ConnectionProfileServiceImpl,
    /// 元数据域。
    pub metadata: MetadataServiceImpl,
    /// 结构管理域。
    pub schema: SchemaServiceImpl,
    /// 查询域。
    pub query: QueryServiceImpl,
    /// 事务域。
    pub transaction: TransactionServiceImpl,
    /// 表数据域（主键升序浏览 + 参数化行编辑）。
    pub table_data: TableDataServiceImpl,
}

impl Services {
    /// 由共享状态构造全部服务。
    ///
    /// `credentials` 必须与装配 [`SessionManager`] 时用的是同一个存储：写入路径与读取
    /// 路径看到同一份数据，否则刚保存的密码会在连接时变成 `credential.not_found`。
    /// 因此只保留这一个构造入口，不提供「不带凭据存储」的第二条路径。
    #[must_use]
    pub fn new(
        sessions: Arc<SessionManager>,
        drivers: Arc<DriverRegistry>,
        queries: Arc<QueryRegistry>,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        // 行变更批次由表数据域登记，由连接断开或查询会话退役清理。
        let batches = Arc::new(RowChangeBatches::with_default_limit());
        Self {
            system: SystemServiceImpl::new(Arc::clone(&sessions), drivers),
            connection: ConnectionServiceImpl::new(
                Arc::clone(&sessions),
                Arc::clone(&queries),
                Arc::clone(&batches),
            ),
            credential: CredentialServiceImpl::new(credentials),
            profile: ConnectionProfileServiceImpl::default(),
            metadata: MetadataServiceImpl::new(Arc::clone(&sessions)),
            // 事务服务与会话管理共享同一份登记表：`Begin` 绑定的会话必须是
            // `Disconnect` / 断连清理看到的那一个（#44）。
            transaction: TransactionServiceImpl::new(Arc::clone(&sessions)),
            // 表数据浏览与会话共享同一份登记表：游标归驱动，会话由这里解析。
            // 行变更批次的取消登记表（#70）同时交给连接域：断连时要让在途批次停下。
            table_data: TableDataServiceImpl::with_batches(
                Arc::clone(&sessions),
                Arc::clone(&batches),
            ),
            schema: SchemaServiceImpl::new(Arc::clone(&sessions)),
            query: QueryServiceImpl::with_batches(sessions, queries, batches),
        }
    }

    /// 显式注入档案存储，使后端、测试与调用者可指定同一个配置根。
    #[must_use]
    pub fn with_profile_store(mut self, profiles: ProfileStore) -> Self {
        self.profile = ConnectionProfileServiceImpl::new(profiles.clone());
        self.connection.with_profile_store(profiles.clone());
        self.query.with_profile_store(profiles);
        self
    }
    /// Enable durable structure execution using the same authenticated app roots.
    #[must_use]
    pub fn with_schema_storage(mut self, paths: &sqarvo_local_store::AppPaths) -> Self {
        let profiles = ProfileStore::new(paths);
        self.schema.storage(profiles, paths);
        self
    }
}
