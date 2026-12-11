//! 查询域实现。
//!
//! `Execute` 取得会话句柄、登记查询、调用驱动并把结果映射为 Protobuf；
//! `Execute` 的后台任务持有登记与会话执行锁，直到 RPC 接收结果或确认清理。
//! `FetchBatch` 按游标继续拉取，`Cancel` 通知执行任务或中断游标拉取（幂等），
//! `Close` 释放已交付的游标并从登记表移除。
//!
//! 多语句脚本（#187）：一个查询可能携带多个结果集，`first_batch` 只交付第一个
//! 结果集的首批。查询登记必须等到**所有**结果集都交付完毕才释放——单条语句
//! `has_more = false` 不代表查询结束。`FetchBatchResponse.complete` 同样表示
//! 整个查询交付完毕，而非单条语句读完。

use std::sync::Arc;
use std::time::Duration;

use sqarvo_common::{Error, ErrorCode, QueryId, SessionId};
use sqarvo_connection::{RowChangeBatches, SessionManager};
use sqarvo_driver_api::ExecuteRequest;
use sqarvo_local_store::ProfileStore;
use sqarvo_query_engine::QueryRegistry;
use tonic::{Request, Response, Status};

use crate::error::to_status;
use crate::proto::common::v1::Empty;
use crate::proto::services::v1::{
    CancelQueryRequest, CloseQueryRequest, ExecuteQueryRequest, ExecuteQueryResponse,
    ExecuteScriptRequest, FetchBatchRequest, FetchBatchResponse,
    query_service_server::QueryService,
};
use crate::services::mapping;

mod execute;

/// `QueryService` 实现。
pub struct QueryServiceImpl {
    sessions: Arc<SessionManager>,
    queries: Arc<QueryRegistry>,
    batches: Arc<RowChangeBatches>,
    profiles: Option<ProfileStore>,
}

impl QueryServiceImpl {
    /// 构造服务。
    #[must_use]
    pub fn new(sessions: Arc<SessionManager>, queries: Arc<QueryRegistry>) -> Self {
        Self::with_batches(
            sessions,
            queries,
            Arc::new(RowChangeBatches::with_default_limit()),
        )
    }

    /// Use the same row-change registrations as the connection and table services.
    #[must_use]
    pub fn with_batches(
        sessions: Arc<SessionManager>,
        queries: Arc<QueryRegistry>,
        batches: Arc<RowChangeBatches>,
    ) -> Self {
        Self {
            sessions,
            queries,
            batches,
            profiles: None,
        }
    }
    pub(super) fn with_profile_store(&mut self, profiles: ProfileStore) {
        self.profiles = Some(profiles);
    }

    async fn execute_sql(
        &self,
        session_id: String,
        sql: String,
        catalog: String,
        max_rows_per_batch: u32,
        timeout_millis: u32,
        script: Option<execute::ScriptAdmission>,
    ) -> Result<Response<ExecuteQueryResponse>, Status> {
        if sql.trim().is_empty() {
            return Err(Status::invalid_argument("SQL must not be empty"));
        }
        let session_id: SessionId = session_id
            .parse()
            .map_err(|_| Status::invalid_argument("Invalid session ID format"))?;

        let handle = self
            .sessions
            .acquire(&session_id)
            .await
            .map_err(to_status)?;

        let max_rows = self
            .queries
            .limits()
            .clamp_batch_rows(Some(max_rows_per_batch).filter(|rows| *rows > 0));
        // ADR 0030：空串 = 不改变会话当前库（与 v0.3 之前完全一致）。
        let catalog = (!catalog.is_empty()).then_some(catalog);
        // 能力声明先于调用：驱动没声明切库就不发 `USE`，直接告诉客户端不支持。
        if catalog.is_some() && !handle.supports_catalog_switch() {
            return Err(to_status(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The current driver cannot switch databases. Use qualified names in SQL",
            )));
        }
        let (query_id, stopping) = self
            .queries
            .register_execution(session_id)
            .map_err(to_status)?;
        // `auto_commit` 在 v0.1 无意义：SQLite 默认自动提交，事务由 M4 接线。
        let execution = ExecuteRequest {
            query_id,
            sql,
            max_rows: Some(max_rows),
            // 超时由服务端统一计时，驱动不需要重复实现。
            timeout: None,
        };

        let owner = execute::ExecuteOwner::new(
            Arc::clone(&self.sessions),
            Arc::clone(&self.queries),
            Arc::clone(&self.batches),
            execution,
            stopping,
            script,
        );
        owner
            .reply(handle, catalog, timeout_from_millis(timeout_millis))
            .await
            .map(Response::new)
    }
}

#[tonic::async_trait]
impl QueryService for QueryServiceImpl {
    async fn execute(
        &self,
        request: Request<ExecuteQueryRequest>,
    ) -> Result<Response<ExecuteQueryResponse>, Status> {
        let request = request.into_inner();
        self.execute_sql(
            request.session_id,
            request.sql,
            request.catalog,
            request.max_rows_per_batch,
            request.timeout_millis,
            None,
        )
        .await
    }

    async fn execute_script(
        &self,
        request: Request<ExecuteScriptRequest>,
    ) -> Result<Response<ExecuteQueryResponse>, Status> {
        let request = request.into_inner();
        if request.sql.len() > 1024 * 1024 || request.sql.contains('\0') {
            return Err(Status::invalid_argument(
                "Expected a SQL file of at most 1 MiB without NUL bytes",
            ));
        }
        let profile_id = uuid::Uuid::parse_str(&request.profile_id)
            .map_err(|_| Status::invalid_argument("Invalid SQL file profile ID"))?;
        if profile_id.is_nil() || request.profile_revision == 0 || request.catalog.is_empty() {
            return Err(Status::invalid_argument(
                "SQL file execution requires a confirmed profile revision and catalog",
            ));
        }
        let profiles = self
            .profiles
            .clone()
            .ok_or_else(|| Status::failed_precondition("Saved profiles are unavailable"))?;
        let script = execute::ScriptAdmission {
            profiles,
            profile_id,
            revision: request.profile_revision,
            catalog: request.catalog,
        };
        self.execute_sql(
            request.session_id,
            request.sql,
            String::new(),
            0,
            0,
            Some(script),
        )
        .await
    }

    async fn fetch_batch(
        &self,
        request: Request<FetchBatchRequest>,
    ) -> Result<Response<FetchBatchResponse>, Status> {
        let request = request.into_inner();
        let query_id = parse_query_id(&request.query_id)?;
        let session_id = self.queries.cursor_session(&query_id).ok_or_else(|| {
            // 与其他路径一致：错误必须带稳定错误码，客户端才能分支处理。
            to_status(Error::not_found(
                ErrorCode::QUERY_NOT_FOUND,
                "The query does not exist or has ended",
            ))
        })?;
        let handle = self
            .sessions
            .acquire(&session_id)
            .await
            .map_err(to_status)?;

        let max_rows = self
            .queries
            .limits()
            .clamp_batch_rows(Some(request.max_rows).filter(|rows| *rows > 0));
        let cursor = (!request.page_token.is_empty()).then_some(request.page_token.as_str());

        let batch = match handle
            .fetch(&query_id, request.statement_index, cursor, max_rows)
            .await
        {
            Ok(batch) => batch,
            Err(error) => return Err(to_status(error)),
        };

        let mut response = mapping::fetch_response(&batch)?;
        // `complete` 表示整个查询交付完毕：多语句脚本里单条语句读完
        // 不代表查询结束（#187）。单语句行为不变：最后一批即 complete。
        response.complete = !batch.has_more
            && self
                .queries
                .finish_statement(&query_id, batch.statement_index);
        Ok(Response::new(response))
    }

    async fn cancel(
        &self,
        request: Request<CancelQueryRequest>,
    ) -> Result<Response<Empty>, Status> {
        let query_id = parse_query_id(&request.into_inner().query_id)?;

        // A pending Execute has its own cancellation and settlement owner.
        // After handoff, retain the existing out-of-band Fetch cancellation.
        if let Ok((_, Some(session_id))) = self.queries.cancel_with_cursor(&query_id)
            && let Ok(handle) = self.sessions.acquire(&session_id).await
            && let Err(error) = handle.cancel(&query_id).await
            && error.code() != ErrorCode::QUERY_NOT_FOUND
        {
            return Err(to_status(error));
        }
        Ok(Response::new(Empty {}))
    }

    async fn close(&self, request: Request<CloseQueryRequest>) -> Result<Response<Empty>, Status> {
        let query_id = parse_query_id(&request.into_inner().query_id)?;
        if std::env::var("SQARVO_QA_QUERY_CLOSE").as_deref() == Ok("fail") {
            return Err(Status::failed_precondition("QA cursor release failure"));
        }

        if let Some(session_id) = self.queries.cursor_session(&query_id) {
            let handle = self
                .sessions
                .acquire(&session_id)
                .await
                .map_err(to_status)?;
            if let Err(error) = handle.close_query(&query_id).await
                && error.code() != ErrorCode::QUERY_NOT_FOUND
            {
                // Keep the registration until the driver confirms release or absence.
                return Err(to_status(error));
            }
            let _ = self.queries.complete(&query_id);
        }
        // 幂等：未知或已结束的查询同样返回成功。
        Ok(Response::new(Empty {}))
    }
}

fn timeout_from_millis(millis: u32) -> Option<Duration> {
    (millis > 0).then(|| Duration::from_millis(u64::from(millis)))
}

fn parse_query_id(raw: &str) -> Result<QueryId, Status> {
    raw.parse()
        .map_err(|_| Status::invalid_argument("Invalid query ID format"))
}
