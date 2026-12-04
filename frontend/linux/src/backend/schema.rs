//! Authenticated SchemaService calls for structure workspaces.

use std::time::Duration;

use super::{client::BackendClient, worker::WorkerHandle};
use crate::l10n;
use crate::proto::services::v1::{
    ApplyPlanRequest, GetFieldCapabilitiesRequest, GetOperationRequest, PrepareSaveRequest,
    PreviewPlanRequest, PreviewPlanResponse, ReadSnapshotRequest, ReadSnapshotResponse,
    SchemaFieldCapabilities, SchemaOperation, SchemaOperationState,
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
    PrepareSave(PrepareSaveRequest),
}

#[derive(Debug)]
pub(crate) enum Response {
    Snapshot(Box<ReadSnapshotResponse>),
    Capabilities(SchemaFieldCapabilities),
    Plan(PreviewPlanResponse),
    Operation(SchemaOperation),
    Prepared(Option<SchemaOperation>),
    ApplyRejected(SettlementError),
}

pub(crate) async fn read(client: &BackendClient, read: Read) -> Result<Response, String> {
    let mut schema = client
        .schema_service()
        .map_err(|_| l10n::t("table_design.disconnected").to_owned())?;
    let timeout = Duration::from_secs(if matches!(read, Read::Apply(_)) {
        34
    } else {
        6
    });
    let recovery = matches!(read, Read::PrepareSave(_));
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
                    Err(error) if is_definite_rejection(&error) => {
                        Ok(Response::ApplyRejected(match stable_code(&error) {
                            Some("schema.unsettled") => SettlementError::NeedsRecovery,
                            Some("schema.stale") => SettlementError::Stale,
                            _ => SettlementError::Rejected(status_reason(error)),
                        }))
                    }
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
            Read::PrepareSave(request) => {
                eprintln!("[db-rpc] PrepareSave");
                schema
                    .prepare_save(request)
                    .await
                    .map(|result| Response::Prepared(result.into_inner().reconciled))
            }
        }
    })
    .await
    .map_err(|_| l10n::t("table_design.read_timeout").to_owned())?;
    result.map_err(if recovery {
        recovery_reason
    } else {
        status_reason
    })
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
        Some("schema.stale" | "schema.unsettled" | "schema.limit")
    )
}

fn status_reason(status: tonic::Status) -> String {
    use tonic::Code;
    let key = match (status.code(), stable_code(&status)) {
        (_, Some("schema.stale")) => "table_design.plan_stale",
        (_, Some("schema.unsettled")) => "table_design.plan_unsettled",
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

fn recovery_reason(status: tonic::Status) -> String {
    use tonic::Code;
    let key = match (status.code(), stable_code(&status), status.message()) {
        (_, Some("schema.stale"), _) => "object_tree.schema_recovery_changed",
        (_, Some("schema.unsettled"), _) => "table_design.save_previous_connection",
        (Code::NotFound, _, _) => "object_tree.schema_recovery_empty",
        (Code::DeadlineExceeded | Code::Unavailable, _, _) => "table_design.read_timeout",
        (
            _,
            Some("schema.blocked"),
            "The original database worker could still be running"
            | "A structure operation or recovery is already running for this driver"
            | "Use a new validated session to verify the original worker has stopped",
        ) => "object_tree.schema_recovery_running",
        (
            _,
            Some("schema.blocked"),
            "Complete native structure could not be verified for recovery",
        ) => "object_tree.schema_recovery_incomplete",
        (Code::FailedPrecondition, _, _) => "object_tree.schema_recovery_incomplete",
        _ => return status_reason(status),
    };
    l10n::t(key).to_owned()
}

/// An explicit server rejection and an unverified dispatch must remain distinct.
#[derive(Debug)]
pub(crate) enum SettlementError {
    Rejected(String),
    Unresolved(String),
    NeedsRecovery,
    Stale,
}

impl std::fmt::Display for SettlementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Unresolved(message) => formatter.write_str(message),
            Self::NeedsRecovery => formatter.write_str(l10n::t("table_design.plan_unsettled")),
            Self::Stale => formatter.write_str(l10n::t("table_design.plan_stale")),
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
    Err(SettlementError::Unresolved(l10n::tf(
        "table_design.operation_unverified",
        &[("id", plan.operation_id.clone())],
    )))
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
