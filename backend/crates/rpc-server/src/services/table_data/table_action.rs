//! Validate and settle whole-table writes independently of the RPC waiter.

use sqarvo_common::{Error, ErrorCode};
use sqarvo_driver_api::{
    ObjectKind,
    table_action::{TableAction, impact_changed},
};
use tonic::{Response, Status};

use super::{Empty, SessionManager, object_ref_from_proto, to_status};
use crate::proto::services::v1::{
    ExecuteTableActionRequest, ObjectRef, ResolveTableActionImpactRequest,
    ResolveTableActionImpactResponse, TableAction as WireAction, TableActionRelation,
};

static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(super) async fn execute(
    sessions: &SessionManager,
    request: ExecuteTableActionRequest,
) -> Result<Response<Empty>, Status> {
    if !request.acknowledge_risk {
        return Err(to_status(Error::failed_precondition(
            ErrorCode::TABLE_DATA_CONFIRMATION_REQUIRED,
            "Confirm the whole-table action before executing it",
        )));
    }
    let action = action_from_wire(request.action).ok_or_else(invalid_target)?;
    let object = object_ref_from_proto(request.object.as_ref().ok_or_else(invalid_target)?)?;
    let name = &object.qualified_name;
    if object.kind != ObjectKind::Table
        || (name.catalog.is_none() && name.schema.is_none())
        || [
            name.catalog.as_deref(),
            name.schema.as_deref(),
            Some(&name.name),
        ]
        .into_iter()
        .flatten()
        .any(|part| part.is_empty() || part.len() > 1024 || part.contains('\0'))
    {
        return Err(invalid_target());
    }
    let permit = LIMIT
        .try_acquire()
        .map_err(|_| Status::resource_exhausted("Too many whole-table actions are in progress"))?;
    let handle = sessions
        .acquire(&object.session_id)
        .await
        .map_err(to_status)?;
    if !handle.summary().capabilities.contains(&action.capability()) {
        return Err(to_status(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The driver does not support this table action",
        )));
    }
    if request.unrelated_editors.len() > 64 {
        return Err(Status::invalid_argument(
            "Too many disconnected table-action editors",
        ));
    }
    let mut guarded = Vec::with_capacity(request.unrelated_editors.len());
    for editor in request.unrelated_editors {
        let detached = editor.object.as_ref().ok_or_else(invalid_target)?;
        let detached = object_ref_from_proto(detached)?;
        let id = editor
            .proof_id
            .parse()
            .map_err(|_| to_status(impact_changed()))?;
        if !sessions.editor_session_released(&detached).await {
            return Err(to_status(impact_changed()));
        }
        guarded.push(
            sessions
                .retained_editor(&id, &detached)
                .ok_or_else(|| to_status(impact_changed()))?,
        );
    }
    tokio::spawn(async move {
        let _permit = permit;
        handle.execute_table_action(object, action, guarded).await
    })
    .await
    .map_err(|_| Status::unknown("The table action outcome could not be verified"))?
    .map_err(to_status)?;
    Ok(Response::new(Empty {}))
}

pub(super) async fn resolve_impact(
    sessions: &SessionManager,
    request: ResolveTableActionImpactRequest,
) -> Result<Response<ResolveTableActionImpactResponse>, Status> {
    if request.editors.len() > 64
        || request
            .disconnected_query_ids
            .keys()
            .any(|index| *index as usize >= request.editors.len())
    {
        return Err(Status::invalid_argument("Invalid table-action editor list"));
    }
    let unavailable =
        || Status::failed_precondition("The table action target domain could not be verified");
    let target = object_ref_from_proto(request.target.as_ref().ok_or_else(invalid_target)?)?;
    let handle = sessions
        .acquire(&target.session_id)
        .await
        .map_err(|_| unavailable())?;
    let domain = handle
        .table_action_impact_scope(&target)
        .await
        .ok()
        .flatten()
        .ok_or_else(unavailable)?;
    let action = action_from_wire(request.action);
    let mut editors = Vec::with_capacity(request.editors.len());
    for (index, editor) in (0_u32..).zip(&request.editors) {
        let proof = request
            .disconnected_query_ids
            .get(&index)
            .map(String::as_str);
        let relation = match editor_scope(sessions, editor, proof).await {
            Some((scope, _)) if scope != domain => TableActionRelation::DifferentDomain,
            Some((_, detached)) => {
                if let (Some(action), Some(detached)) = (action, detached)
                    && handle
                        .table_action_is_independent(target.clone(), action, detached)
                        .await
                        .unwrap_or(false)
                {
                    TableActionRelation::UnrelatedTable
                } else {
                    TableActionRelation::SameDomain
                }
            }
            None => TableActionRelation::Unverified,
        };
        editors.push(relation as i32);
    }
    Ok(Response::new(ResolveTableActionImpactResponse { editors }))
}

async fn editor_scope(
    sessions: &SessionManager,
    reference: &ObjectRef,
    proof: Option<&str>,
) -> Option<(
    sqarvo_connection::ImpactScope,
    Option<sqarvo_driver_api::table_action::ProtectedEditor>,
)> {
    let object = object_ref_from_proto(reference).ok()?;
    let retained = proof
        .and_then(|id| id.parse().ok())
        .and_then(|id| sessions.retained_editor(&id, &object));
    match sessions.acquire(&object.session_id).await {
        Ok(handle) => {
            let live = handle
                .table_action_impact_scope(&object)
                .await
                .ok()
                .flatten()?;
            if proof.is_none() || retained.is_some_and(|(scope, _)| scope == live) {
                Some((live, None))
            } else {
                None
            }
        }
        Err(error) if error.code() == ErrorCode::SESSION_NOT_FOUND => {
            let (scope, editor) = retained?;
            let released = sessions.editor_session_released(&object).await;
            Some((scope, released.then_some(editor)))
        }
        Err(_) => None,
    }
}

fn action_from_wire(action: i32) -> Option<TableAction> {
    match WireAction::try_from(action).ok()? {
        WireAction::Empty => Some(TableAction::Empty),
        WireAction::Truncate => Some(TableAction::Truncate),
        WireAction::Unspecified => None,
    }
}

fn invalid_target() -> Status {
    to_status(Error::invalid_argument(
        ErrorCode::CONFIG_INVALID,
        "A whole-table action requires an explicit action and a qualified table",
    ))
}
