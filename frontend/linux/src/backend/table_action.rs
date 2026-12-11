//! gRPC transport for confirmed whole-table actions.

use super::{client::BackendClient, schema::SettlementError};
use crate::l10n;
use crate::proto::services::v1::{
    ExecuteTableActionRequest, ResolveTableActionImpactRequest, TableActionRelation,
};

pub(super) async fn execute(
    client: &BackendClient,
    request: ExecuteTableActionRequest,
) -> Result<(), SettlementError> {
    let mut service = client
        .table_data_service()
        .map_err(|error| SettlementError::Unresolved(error.short()))?;
    tokio::time::timeout(
        std::time::Duration::from_secs(50),
        service.execute_table_action(request),
    )
    .await
    .map_err(|_| {
        SettlementError::Unresolved(l10n::t("object_tree.table_action_unknown").to_owned())
    })?
    .map_err(|status| {
        let failure = super::table::failure_from_status(&status);
        match failure.code() {
            "table_data.action_impact_changed" => SettlementError::Rejected(failure.message()),
            "table_data.action_outcome_unknown" => {
                SettlementError::Unresolved(l10n::t("object_tree.table_action_unknown").to_owned())
            }
            _ => SettlementError::Unresolved(l10n::tf(
                "object_tree.table_action_unconfirmed",
                &[("reason", failure.message())],
            )),
        }
    })?;
    Ok(())
}

pub(super) async fn resolve_impact(
    client: &BackendClient,
    request: ResolveTableActionImpactRequest,
) -> Result<Vec<TableActionRelation>, String> {
    let unavailable = || l10n::t("object_tree.target_unavailable").to_owned();
    let count = request.editors.len();
    let mut service = client.table_data_service().map_err(|error| error.short())?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        service.resolve_table_action_impact(request),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?
    .into_inner();
    if response.editors.len() != count {
        return Err(unavailable());
    }
    Ok(response
        .editors
        .into_iter()
        .map(|relation| {
            TableActionRelation::try_from(relation).unwrap_or(TableActionRelation::Unverified)
        })
        .collect())
}
