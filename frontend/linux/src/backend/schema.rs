//! Authenticated SchemaService calls for structure workspaces.

use std::time::Duration;

use super::{
    client::BackendClient,
    query::{ColumnView, RowView, column_from_proto, rows_from_proto},
    worker::WorkerHandle,
};
use crate::l10n;
use crate::proto::services::v1::{
    ApplyPlanRequest, CancelViewPreviewRequest, GetFieldCapabilitiesRequest, GetOperationRequest,
    PreviewPlanRequest, PreviewPlanResponse, PreviewViewDataRequest, ReadSnapshotRequest,
    ReadSnapshotResponse, SchemaFieldCapabilities, SchemaOperation, SchemaOperationState,
    ViewPreviewState,
};

#[derive(Debug)]
pub(crate) enum Read {
    Snapshot {
        tab_id: String,
        request: ReadSnapshotRequest,
    },
    Capabilities(GetFieldCapabilitiesRequest),
    Preview(PreviewPlanRequest),
    Apply(ApplyPlanRequest),
    Operation(GetOperationRequest),
    ViewData {
        tab_id: String,
        request: PreviewViewDataRequest,
    },
    CancelViewData {
        tab_id: String,
        request: CancelViewPreviewRequest,
    },
}

/// Materialized, bounded read-only preview in the shared grid representation.
#[derive(Debug)]
pub(crate) struct ViewData {
    pub columns: Vec<ColumnView>,
    pub rows: Vec<RowView>,
    pub state: ViewPreviewState,
    pub source_tables: Option<Vec<String>>,
}

#[derive(Debug)]
pub(crate) enum Response {
    Snapshot(Box<ReadSnapshotResponse>),
    Capabilities(SchemaFieldCapabilities),
    Plan(PreviewPlanResponse),
    Operation(SchemaOperation),
    ApplyRejected(SettlementError),
    ViewData(ViewData),
    ViewDataRejected(String),
    ViewDataStopRequested,
}

impl Read {
    pub(crate) fn tab_session(&self) -> Option<(&str, &str)> {
        match self {
            Self::Snapshot { tab_id, request } => Some((tab_id, &request.session_id)),
            Self::ViewData { tab_id, request } => Some((tab_id, &request.session_id)),
            Self::CancelViewData { tab_id, request } => Some((tab_id, &request.session_id)),
            _ => None,
        }
    }
}

pub(crate) async fn read(client: &BackendClient, read: Read) -> Result<Response, String> {
    let mut schema = client
        .schema_service()
        .map_err(|_| l10n::t("table_design.disconnected").to_owned())?;
    let timeout = Duration::from_secs(match &read {
        Read::Apply(_) => 34,
        Read::ViewData { .. } => 15,
        _ => 6,
    });
    let result = tokio::time::timeout(timeout, async {
        match read {
            Read::Snapshot { request, .. } => {
                eprintln!("[db-rpc] ReadSnapshot");
                schema
                    .read_snapshot(request)
                    .await
                    .map(|result| Response::Snapshot(Box::new(result.into_inner())))
            }
            Read::Capabilities(request) => {
                eprintln!("[db-rpc] GetFieldCapabilities");
                schema
                    .get_field_capabilities(request)
                    .await
                    .map(|result| Response::Capabilities(result.into_inner()))
            }
            Read::Preview(request) => {
                eprintln!("[db-rpc] PreviewPlan");
                schema
                    .preview_plan(request)
                    .await
                    .map(|result| Response::Plan(result.into_inner()))
            }
            Read::Apply(request) => {
                eprintln!("[db-rpc] ApplyPlan");
                match schema.apply_plan(request).await {
                    Err(error) if is_definite_rejection(&error) => Ok(Response::ApplyRejected(
                        SettlementError::Rejected(status_reason(error)),
                    )),
                    result => result.map(|reply| Response::Operation(reply.into_inner())),
                }
            }
            Read::Operation(request) => {
                eprintln!("[db-rpc] GetOperation");
                schema
                    .get_operation(request)
                    .await
                    .map(|result| Response::Operation(result.into_inner()))
            }
            Read::ViewData { request, .. } => {
                eprintln!("[db-rpc] PreviewViewData");
                match schema.preview_view_data(request).await {
                    Ok(response) => {
                        let response = response.into_inner();
                        let state = ViewPreviewState::try_from(response.state)
                            .ok()
                            .filter(|state| *state != ViewPreviewState::Unspecified)
                            .ok_or_else(|| {
                                tonic::Status::internal("Unrecognized view preview settlement")
                            })?;
                        let source_tables = response
                            .result_meta
                            .is_some()
                            .then_some(response.source_tables);
                        Ok(Response::ViewData(ViewData {
                            columns: response.result_meta.map_or_else(Vec::new, |meta| {
                                meta.columns.iter().map(column_from_proto).collect()
                            }),
                            rows: rows_from_proto(&response.rows, 1),
                            state,
                            source_tables,
                        }))
                    }
                    Err(error)
                        if stable_code(&error) != Some("mariadb.schema_session_retired")
                            && matches!(
                                error.code(),
                                tonic::Code::InvalidArgument
                                    | tonic::Code::PermissionDenied
                                    | tonic::Code::Unauthenticated
                                    | tonic::Code::Unimplemented
                                    | tonic::Code::NotFound
                                    | tonic::Code::FailedPrecondition
                                    | tonic::Code::ResourceExhausted
                            ) =>
                    {
                        Ok(Response::ViewDataRejected(view_preview_reason(error)))
                    }
                    Err(error) => Err(error),
                }
            }
            Read::CancelViewData { request, .. } => {
                eprintln!("[db-rpc] CancelViewPreview");
                schema
                    .cancel_view_preview(request)
                    .await
                    .map(|_| Response::ViewDataStopRequested)
            }
        }
    })
    .await
    .map_err(|_| l10n::t("table_design.read_timeout").to_owned())?;
    result.map_err(status_reason)
}

fn view_preview_reason(status: tonic::Status) -> String {
    use tonic::Code;
    let key = match status.code() {
        Code::PermissionDenied | Code::Unauthenticated => "view_design.preview_permission",
        Code::ResourceExhausted => "view_design.preview_budget",
        Code::NotFound => "view_design.preview_source_missing",
        Code::InvalidArgument | Code::Unimplemented => "view_design.preview_unsafe",
        _ => "view_design.preview_context",
    };
    let code = stable_code(&status).map_or_else(|| status.code().to_string(), str::to_owned);
    l10n::tf(
        "view_design.preview_error_with_code",
        &[("reason", l10n::t(key).to_owned()), ("code", code)],
    )
}

fn stable_code(status: &tonic::Status) -> Option<&str> {
    status.metadata().get("sqarvo-error-code")?.to_str().ok()
}

fn is_definite_rejection(status: &tonic::Status) -> bool {
    use tonic::Code;
    matches!(
        status.code(),
        Code::InvalidArgument
            | Code::PermissionDenied
            | Code::Unauthenticated
            | Code::Unimplemented
            | Code::NotFound
    ) || matches!(
        stable_code(status),
        Some(
            "schema.stale"
                | "schema.unsettled"
                | "schema.conflict_busy"
                | "schema.name_conflict"
                | "schema.limit"
        )
    )
}

fn status_reason(status: tonic::Status) -> String {
    use tonic::Code;
    let key = match (status.code(), stable_code(&status)) {
        (_, Some("schema.stale")) => "table_design.plan_stale",
        (_, Some("schema.conflict_busy")) => "table_design.operation_conflict",
        (_, Some("schema.unsettled")) => "table_design.operation_locked",
        (_, Some("schema.name_conflict")) => "table_design.target_exists",
        (_, Some("schema.not_implemented")) => "table_design.plan_unsupported",
        (Code::PermissionDenied | Code::Unauthenticated, _) => "table_design.plan_permission",
        (Code::Unimplemented, _) => "table_design.engine_unsupported",
        (Code::FailedPrecondition, _) => "table_design.plan_evidence",
        _ => {
            return l10n::tf(
                "table_design.rpc_failed",
                &[("code", status.code().to_string())],
            );
        }
    };
    l10n::t(key).to_owned()
}

/// An explicit server rejection and an unverified dispatch must remain distinct.
#[derive(Debug)]
pub(crate) enum SettlementError {
    Rejected(String),
    Unresolved(String),
}

impl std::fmt::Display for SettlementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Unresolved(message) => formatter.write_str(message),
        }
    }
}

/// Dispatch once, then inspect the original operation if its result is uncertain or still running.
pub(crate) async fn settle(
    worker: &WorkerHandle,
    session: &str,
    plan: &PreviewPlanResponse,
) -> Result<SchemaOperation, SettlementError> {
    let request = ApplyPlanRequest {
        session_id: session.to_owned(),
        plan_id: plan.plan_id.clone(),
        operation_id: plan.operation_id.clone(),
        revision: plan.revision,
    };
    let mut last_receipt = match worker.read_schema(Read::Apply(request)).await {
        Ok(Response::ApplyRejected(error)) => return Err(error),
        Ok(Response::Operation(operation)) if operation.operation_id == plan.operation_id => {
            if terminal(&operation) {
                return Ok(operation);
            }
            Some(operation)
        }
        _ => None,
    };

    let request = GetOperationRequest {
        session_id: session.to_owned(),
        operation_id: plan.operation_id.clone(),
    };
    let until = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Response::Operation(operation)) =
            worker.read_schema(Read::Operation(request.clone())).await
            && operation.operation_id == plan.operation_id
        {
            if terminal(&operation) {
                return Ok(operation);
            }
            last_receipt = Some(operation);
        }
        if std::time::Instant::now() >= until {
            break;
        }
        gtk::glib::timeout_future(Duration::from_millis(500)).await;
    }
    if let Some(operation) = last_receipt {
        return Ok(operation);
    }
    Err(SettlementError::Unresolved(
        l10n::t("table_design.save_result_unavailable").to_owned(),
    ))
}

fn terminal(operation: &SchemaOperation) -> bool {
    matches!(
        SchemaOperationState::try_from(operation.state),
        Ok(SchemaOperationState::Succeeded
            | SchemaOperationState::Failed
            | SchemaOperationState::Partial
            | SchemaOperationState::Unknown)
    )
}
