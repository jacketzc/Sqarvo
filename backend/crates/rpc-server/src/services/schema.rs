//! Authenticated IPC adapter for the platform-neutral structure engine.

use std::sync::Arc;

use prost::Message;
use sqarvo_common::{Error, ErrorCode, SessionId};
use sqarvo_connection::{SessionHandle, SessionManager};
use sqarvo_driver_api::{ddl, schema as model};
use sqarvo_schema_engine as engine;
use tonic::{Request, Response, Status};
use uuid::Uuid;

use crate::error::to_status;
use crate::proto::services::v1 as pb;

/// Registered-session structure RPCs.
#[derive(Clone)]
pub struct SchemaServiceImpl {
    sessions: Arc<SessionManager>,
    engine: engine::Engine,
}

impl SchemaServiceImpl {
    pub(super) fn new(sessions: Arc<SessionManager>) -> Self {
        Self {
            sessions,
            engine: engine::Engine::default(),
        }
    }

    pub(super) fn storage(
        &mut self,
        profiles: sqarvo_local_store::ProfileStore,
        paths: &sqarvo_local_store::AppPaths,
    ) {
        self.engine.with_storage(profiles, paths);
    }

    async fn session(&self, id: &str) -> Result<SessionHandle, Status> {
        self.sessions
            .acquire_schema(&session_id(id)?)
            .await
            .map_err(to_status)
    }
}

fn session_id(value: &str) -> Result<SessionId, Status> {
    value
        .parse()
        .map_err(|_| Status::invalid_argument("Invalid session ID"))
}

fn uuid(value: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(value).map_err(|_| Status::invalid_argument("Invalid structure identifier"))
}

#[tonic::async_trait]
impl pb::schema_service_server::SchemaService for SchemaServiceImpl {
    async fn preview_view_data(
        &self,
        request: Request<pb::PreviewViewDataRequest>,
    ) -> Result<Response<pb::PreviewViewDataResponse>, Status> {
        use sqarvo_driver_api::view_preview::State;
        let input = request.into_inner();
        let handle = self.session(&input.session_id).await?;
        let output = self
            .engine
            .preview_view_data(handle, uuid(&input.request_id)?, input.catalog, input.sql)
            .await
            .map_err(to_status)?;
        let state = match output.state {
            State::Complete => pb::ViewPreviewState::Complete,
            State::RowLimit => pb::ViewPreviewState::RowLimit,
            State::ByteLimit => pb::ViewPreviewState::ByteLimit,
            State::Cancelled => pb::ViewPreviewState::Cancelled,
            State::TimedOut => pb::ViewPreviewState::TimedOut,
        };
        let result = pb::PreviewViewDataResponse {
            result_meta: output
                .columns
                .map(|columns| crate::proto::common::v1::ResultSetMeta {
                    columns: columns
                        .iter()
                        .map(super::mapping::column_to_proto)
                        .collect(),
                    read_only: true,
                }),
            rows: super::mapping::rows_to_proto(&output.rows)?,
            state: state as i32,
            source_tables: output.source_tables,
        };
        if result.encoded_len() > 2 * sqarvo_driver_api::view_preview::MAX_BYTES {
            return Err(to_status(sqarvo_driver_api::view_preview::limit()));
        }
        Ok(Response::new(result))
    }

    async fn cancel_view_preview(
        &self,
        request: Request<pb::CancelViewPreviewRequest>,
    ) -> Result<Response<crate::proto::common::v1::Empty>, Status> {
        let input = request.into_inner();
        let handle = self.session(&input.session_id).await?;
        self.engine
            .cancel_view_preview(&handle, uuid(&input.request_id)?)
            .map_err(to_status)?;
        Ok(Response::new(crate::proto::common::v1::Empty {}))
    }

    async fn prepare_save(
        &self,
        request: Request<pb::PrepareSaveRequest>,
    ) -> Result<Response<pb::PrepareSaveResponse>, Status> {
        let session = self.session(&request.into_inner().session_id).await?;
        self.engine
            .validate_save_session(&session)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::PrepareSaveResponse::default()))
    }

    async fn get_field_capabilities(
        &self,
        request: Request<pb::GetFieldCapabilitiesRequest>,
    ) -> Result<Response<pb::SchemaFieldCapabilities>, Status> {
        let session = self.session(&request.into_inner().session_id).await?;
        let capabilities = session
            .schema_field_capabilities()
            .ok_or_else(|| to_status(model::unsupported()))?;
        Ok(Response::new(field_capabilities(capabilities)))
    }

    async fn read_snapshot(
        &self,
        request: Request<pb::ReadSnapshotRequest>,
    ) -> Result<Response<pb::ReadSnapshotResponse>, Status> {
        let request = request.into_inner();
        let session = self.session(&request.session_id).await?;
        let request_target = parse_target(request.target)?;
        let (id, snapshot, fingerprint) = self
            .engine
            .read(&session, request_target)
            .await
            .map_err(to_status)?;
        let capabilities = session.schema_field_capabilities().map(|mut caps| {
            let permission_only = snapshot
                .actions
                .values()
                .any(|value| *value == model::Availability::PermissionDenied)
                && !snapshot.actions.values().any(|value| {
                    matches!(
                        value,
                        model::Availability::Available | model::Availability::Unknown
                    )
                });
            caps.read_only |= !snapshot.exists
                || snapshot.target.kind != model::SchemaKind::Table
                || snapshot.coverage.get("columns") != Some(&model::Availability::Available)
                || snapshot.coverage.get("native_definition")
                    != Some(&model::Availability::Available)
                || permission_only
                || snapshot
                    .coverage
                    .get("field_editing")
                    .is_some_and(|value| *value != model::Availability::Available);
            field_capabilities(caps)
        });
        Ok(Response::new(snapshot_response(
            id,
            snapshot,
            fingerprint,
            capabilities,
        )))
    }

    async fn preview_plan(
        &self,
        request: Request<pb::PreviewPlanRequest>,
    ) -> Result<Response<pb::PreviewPlanResponse>, Status> {
        let request = request.into_inner();
        if request.encoded_len() > 128 * 1024
            || request.steps.len() > 8
            || request
                .steps
                .iter()
                .any(|step| step.encoded_len() > 32 * 1024)
        {
            return Err(to_status(Error::resource_exhausted(
                ErrorCode::SCHEMA_LIMIT,
                "The draft exceeds the plan budget",
            )));
        }
        let session = self.session(&request.session_id).await?;
        let inputs = request
            .steps
            .into_iter()
            .map(draft_step)
            .collect::<Result<_, _>>()?;
        let preview = self
            .engine
            .preview(&session, uuid(&request.draft_id)?, request.revision, inputs)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::PreviewPlanResponse {
            plan_id: preview.id.to_string(),
            operation_id: preview.operation.to_string(),
            revision: preview.revision,
            valid_for_seconds: preview.valid_for_seconds,
            atomicity: match preview.atomicity {
                model::Atomicity::Transactional => pb::SchemaAtomicity::Transactional,
                model::Atomicity::ImplicitCommit => pb::SchemaAtomicity::ImplicitCommit,
            } as i32,
            steps: preview.steps.into_iter().map(preview_step).collect(),
        }))
    }

    async fn apply_plan(
        &self,
        request: Request<pb::ApplyPlanRequest>,
    ) -> Result<Response<pb::SchemaOperation>, Status> {
        let request = request.into_inner();
        let session = self.session(&request.session_id).await?;
        let result = self
            .engine
            .apply(
                session,
                uuid(&request.plan_id)?,
                uuid(&request.operation_id)?,
                request.revision,
            )
            .await
            .map_err(to_status)?;
        Ok(Response::new(operation(result)))
    }

    async fn get_operation(
        &self,
        request: Request<pb::GetOperationRequest>,
    ) -> Result<Response<pb::SchemaOperation>, Status> {
        let request = request.into_inner();
        let id = session_id(&request.session_id)?;
        let session = self.sessions.acquire_schema(&id).await.ok();
        let result = self
            .engine
            .get(
                &id.to_string(),
                session.as_ref(),
                uuid(&request.operation_id)?,
            )
            .await
            .map_err(to_status)?;
        Ok(Response::new(operation(result)))
    }

    async fn list_unsettled_operations(
        &self,
        request: Request<pb::ListUnsettledOperationsRequest>,
    ) -> Result<Response<pb::ListUnsettledOperationsResponse>, Status> {
        let session = self.session(&request.into_inner().session_id).await?;
        let records = self.engine.unsettled(&session).await.map_err(to_status)?;
        Ok(Response::new(pb::ListUnsettledOperationsResponse {
            operations: records.into_iter().map(operation).collect(),
        }))
    }

    async fn inspect_recovery(
        &self,
        _request: Request<pb::GetOperationRequest>,
    ) -> Result<Response<pb::InspectRecoveryResponse>, Status> {
        Err(Status::unimplemented(
            "Historical recovery has been retired",
        ))
    }

    async fn resolve_recovery(
        &self,
        _request: Request<pb::ResolveRecoveryRequest>,
    ) -> Result<Response<pb::SchemaOperation>, Status> {
        Err(Status::unimplemented(
            "Historical recovery has been retired",
        ))
    }
}

fn parse_target(target: Option<pb::SchemaTarget>) -> Result<model::SchemaTarget, Status> {
    let target = target.ok_or_else(|| Status::invalid_argument("Missing structure target"))?;
    let kind = match pb::SchemaObjectKind::try_from(target.kind).ok() {
        Some(pb::SchemaObjectKind::Table) => model::SchemaKind::Table,
        Some(pb::SchemaObjectKind::View) => model::SchemaKind::View,
        _ => return Err(Status::invalid_argument("Invalid structure target kind")),
    };
    Ok(model::SchemaTarget {
        catalog: target.catalog,
        schema: target.schema,
        kind,
        name: target.name,
    })
}

fn target(target: model::SchemaTarget) -> pb::SchemaTarget {
    let kind = match target.kind {
        model::SchemaKind::Table => pb::SchemaObjectKind::Table,
        model::SchemaKind::View => pb::SchemaObjectKind::View,
    } as i32;
    pb::SchemaTarget {
        catalog: target.catalog,
        schema: target.schema,
        kind,
        name: target.name,
    }
}

fn availability(value: model::Availability) -> i32 {
    let value = match value {
        model::Availability::Unknown => pb::SchemaAvailability::Unknown,
        model::Availability::Available => pb::SchemaAvailability::Available,
        model::Availability::Unsupported => pb::SchemaAvailability::Unsupported,
        model::Availability::NotImplemented => pb::SchemaAvailability::NotImplemented,
        model::Availability::PermissionDenied => pb::SchemaAvailability::PermissionDenied,
    };
    value as i32
}

fn field_capabilities(capabilities: model::FieldCapabilities) -> pb::SchemaFieldCapabilities {
    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    let mut structure_capabilities = strings(capabilities.structure);
    if capabilities.view_preview {
        structure_capabilities.push("view.preview".into());
    }
    if capabilities.view_preview_cancel {
        structure_capabilities.push("view.preview.cancel".into());
    }
    pb::SchemaFieldCapabilities {
        read_only: capabilities.read_only,
        editable_properties: strings(capabilities.properties),
        structure_capabilities,
        types: capabilities
            .types
            .into_iter()
            .map(|field| {
                use ddl::ColumnType as T;
                use pb::SchemaType as P;
                let kind = match field.kind {
                    T::Integer => P::Integer,
                    T::Bigint => P::Bigint,
                    T::Varchar(_) => P::Varchar,
                    T::Text => P::Text,
                    T::Decimal { .. } => P::Decimal,
                    T::Boolean => P::Boolean,
                    T::Date => P::Date,
                    T::Datetime => P::Datetime,
                    T::Timestamp => P::Timestamp,
                    T::Blob => P::Blob,
                };
                pb::SchemaFieldType {
                    kind: kind as i32,
                    name: field.name.into(),
                    aliases: strings(field.aliases),
                    editable_properties: strings(field.properties),
                }
            })
            .collect(),
    }
}

fn snapshot_response(
    id: Uuid,
    snapshot: model::Snapshot,
    fingerprint: String,
    field_capabilities: Option<pb::SchemaFieldCapabilities>,
) -> pb::ReadSnapshotResponse {
    pb::ReadSnapshotResponse {
        snapshot_id: id.to_string(),
        identity_evidence: snapshot.identity_evidence(),
        field_capabilities,
        target: Some(target(snapshot.target)),
        fingerprint,
        exists: snapshot.exists,
        columns: snapshot
            .columns
            .into_iter()
            .map(|column| {
                use model::DefaultValue as D;
                use pb::SchemaDefaultKind as K;
                let (kind, text) = match column.default {
                    D::Unknown => (K::Unknown, None),
                    D::Absent => (K::Absent, None),
                    D::Null => (K::Null, None),
                    D::Constant(value) => (K::Constant, Some(value)),
                    D::Expression(value) => (K::Expression, Some(value)),
                    D::Native(value) => (K::Native, Some(value)),
                };
                pb::SchemaColumn {
                    name: column.name,
                    declared_type: column.declared_type,
                    nullable: column.nullable,
                    default_kind: kind as i32,
                    default_text: text,
                    properties: column.properties.into_iter().collect(),
                }
            })
            .collect(),
        primary_key: snapshot.primary_key,
        indexes: snapshot
            .indexes
            .into_iter()
            .map(|index| pb::SchemaIndex {
                name: index.name,
                unique: index.unique,
                native_definition: index.native_definition,
                properties: index.properties.into_iter().collect(),
                parts: index
                    .parts
                    .into_iter()
                    .map(|part| pb::SchemaIndexPart {
                        column: part.column,
                        properties: part.properties.into_iter().collect(),
                    })
                    .collect(),
            })
            .collect(),
        constraints: snapshot
            .constraints
            .into_iter()
            .map(|constraint| pb::SchemaConstraint {
                kind: constraint.kind,
                name: constraint.name,
                columns: constraint.columns,
                referenced_columns: constraint
                    .referenced_columns
                    .into_iter()
                    .map(|name| pb::SchemaReferencedColumn { name })
                    .collect(),
                properties: constraint.properties.into_iter().collect(),
            })
            .collect(),
        dependencies: snapshot.dependencies.into_iter().map(dependency).collect(),
        options: snapshot.options.into_iter().collect(),
        native_definition: snapshot.native_definition,
        view_query: snapshot.view_query,
        creation_evidence: snapshot.creation_evidence,
        coverage: snapshot
            .coverage
            .into_iter()
            .map(|(key, value)| (key, availability(value)))
            .collect(),
        actions: snapshot
            .actions
            .into_iter()
            .map(|(key, value)| (key, availability(value)))
            .collect(),
    }
}

fn dependency(value: model::Dependency) -> pb::SchemaDependency {
    pb::SchemaDependency {
        kind: value.kind,
        name: value.name,
        native_definition: value.native_definition,
    }
}

fn draft_step(step: pb::SchemaDraftStep) -> Result<engine::DraftStep, Status> {
    use pb::schema_draft_step::Action as PbAction;
    let action = match step
        .action
        .ok_or_else(|| Status::invalid_argument("Missing structure action"))?
    {
        PbAction::CreateTable(table) => ddl::Action::CreateTable {
            columns: table
                .columns
                .into_iter()
                .map(draft_column)
                .collect::<Result<_, _>>()?,
            primary_key: table.primary_key,
            unique_constraints: table
                .unique_constraints
                .into_iter()
                .map(|key| key.columns)
                .collect(),
            if_not_exists: false,
        },
        PbAction::AddColumn(column) => ddl::Action::AddColumn {
            column: draft_column(column)?,
        },
        PbAction::DropColumn(column_name) => ddl::Action::DropColumn { column_name },
        PbAction::RenameColumn(rename) => ddl::Action::RenameColumn {
            column_name: rename.column_name,
            new_name: rename.new_name,
        },
        PbAction::RenameTable(new_table) => ddl::Action::RenameTable { new_table },
        PbAction::DropTable(_) => ddl::Action::DropTable { if_exists: false },
        PbAction::CreateIndex(index) => ddl::Action::CreateIndex {
            index: index.name,
            columns: index.columns,
            unique: index.unique,
        },
        PbAction::DropIndex(index) => ddl::Action::DropIndex { index },
        PbAction::CreateView(query) => ddl::Action::CreateView { query },
        PbAction::AlterView(query) => ddl::Action::AlterView { query },
        PbAction::DropView(_) => ddl::Action::DropView,
    };
    Ok(engine::DraftStep {
        snapshot: uuid(&step.snapshot_id)?,
        action,
    })
}

fn draft_column(column: pb::SchemaDraftColumn) -> Result<ddl::Column, Status> {
    use ddl::ColumnType as T;
    use pb::SchemaType as P;
    let dimensions = (column.length, column.precision, column.scale);
    let invalid = || Status::invalid_argument("Invalid typed column or dimensions");
    let kind = match (
        P::try_from(column.r#type).map_err(|_| invalid())?,
        dimensions,
    ) {
        (P::Integer, (0, 0, 0)) => T::Integer,
        (P::Bigint, (0, 0, 0)) => T::Bigint,
        (P::Varchar, (length @ 1..=4096, 0, 0)) => {
            T::Varchar(u16::try_from(length).map_err(|_| invalid())?)
        }
        (P::Text, (0, 0, 0)) => T::Text,
        (P::Decimal, (0, precision @ 1..=38, scale)) if scale <= precision => T::Decimal {
            precision: u8::try_from(precision).map_err(|_| invalid())?,
            scale: u8::try_from(scale).map_err(|_| invalid())?,
        },
        (P::Boolean, (0, 0, 0)) => T::Boolean,
        (P::Date, (0, 0, 0)) => T::Date,
        (P::Datetime, (0, 0, 0)) => T::Datetime,
        (P::Timestamp, (0, 0, 0)) => T::Timestamp,
        (P::Blob, (0, 0, 0)) => T::Blob,
        _ => return Err(invalid()),
    };
    let default = column
        .default_value
        .map(|default| match default.value {
            Some(pb::schema_literal::Value::NullValue(true)) => Ok(ddl::Literal::Null),
            Some(pb::schema_literal::Value::Boolean(value)) => Ok(ddl::Literal::Boolean(value)),
            Some(pb::schema_literal::Value::Integer(value)) => Ok(ddl::Literal::Integer(value)),
            Some(pb::schema_literal::Value::Decimal(value)) => Ok(ddl::Literal::Decimal(value)),
            Some(pb::schema_literal::Value::Text(value)) => Ok(ddl::Literal::Text(value)),
            _ => Err(Status::invalid_argument("Invalid default literal")),
        })
        .transpose()?;
    Ok(ddl::Column {
        name: column.name,
        kind,
        nullable: column.nullable,
        default,
        identity: column.identity,
    })
}

fn preview_step(preview: engine::PreviewStep) -> pb::SchemaPlanStep {
    use model::ConcurrencyProtection as Protection;
    use pb::SchemaConcurrencyProtection as WireProtection;

    let (risk, impact) = match preview.step.change.action() {
        ddl::Action::CreateTable { .. }
        | ddl::Action::AddColumn { .. }
        | ddl::Action::CreateView { .. } => (pb::SchemaRisk::Additive, "adds_structure"),
        ddl::Action::DropColumn { .. } | ddl::Action::DropTable { .. } => {
            (pb::SchemaRisk::Destructive, "removes_stored_data")
        }
        ddl::Action::DropView => (pb::SchemaRisk::Destructive, "removes_view"),
        ddl::Action::AlterView { .. } => (pb::SchemaRisk::Structural, "changes_view_definition"),
        _ => (pb::SchemaRisk::Structural, "changes_identifiers_or_indexes"),
    };
    pb::SchemaPlanStep {
        target: Some(target(preview.step.target)),
        action: preview.step.change.action().operation().to_owned(),
        sql: preview.step.sql,
        risk: risk as i32,
        impact: impact.to_owned(),
        concurrency_protection: match preview.step.policy.protection {
            Protection::Transaction => WireProtection::Transaction,
            Protection::NativeLock => WireProtection::NativeLock,
            Protection::Optimistic => WireProtection::Optimistic,
            Protection::NativeConflict => WireProtection::NativeConflict,
            Protection::Unsupported => WireProtection::Unsupported,
        } as i32,
        dependencies: preview.dependencies.into_iter().map(dependency).collect(),
        affected_targets: preview.affected.into_iter().map(target).collect(),
    }
}

fn operation(record: engine::Operation) -> pb::SchemaOperation {
    use engine::OperationState as S;
    use pb::SchemaOperationState as P;
    let state = match record.state {
        S::Running => P::Running,
        S::Succeeded => P::Succeeded,
        S::Failed => P::Failed,
        S::Partial => P::Partial,
        S::Unknown => P::Unknown,
    };
    let recovery_confirmed = record.recovery_confirmed();
    pb::SchemaOperation {
        operation_id: record.id.to_string(),
        state: state as i32,
        original_session_id: record.session,
        profile_revision: record.profile_revision,
        recovery_confirmed,
        refresh_required: matches!(state, P::Succeeded | P::Partial | P::Unknown),
        steps: record
            .steps
            .into_iter()
            .map(|receipt| {
                use model::StepState as S;
                use pb::SchemaStepState as P;
                let state = match receipt.state {
                    S::NotRun => P::NotRun,
                    S::Confirmed => P::Confirmed,
                    S::Rejected => P::Rejected,
                    S::RolledBack => P::RolledBack,
                    S::Unconfirmed => P::Unconfirmed,
                };
                pb::SchemaStepReceipt {
                    target: Some(target(receipt.target)),
                    state: state as i32,
                    error_code: receipt.error,
                }
            })
            .collect(),
        affected_targets: record.affected.into_iter().map(target).collect(),
        readback: record.readback.into_iter().map(evidence).collect(),
    }
}

fn evidence(record: engine::Evidence) -> pb::SchemaRecoveryEvidence {
    pb::SchemaRecoveryEvidence {
        target: Some(target(record.target)),
        exists: record.exists,
        fingerprint: record.fingerprint,
        identity_evidence: record.identity_evidence,
        creation_evidence: record.creation_evidence,
    }
}
