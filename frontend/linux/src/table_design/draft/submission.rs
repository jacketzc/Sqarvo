//! Convert losslessly representable draft changes to SchemaService inputs.

use super::{Draft, Field, FieldDefault, Literal, validate_name};
use crate::proto::services::v1::{
    ReadSnapshotResponse, SchemaAvailability, SchemaCreateTable, SchemaDefaultKind,
    SchemaDraftColumn, SchemaLiteral, SchemaRenameColumn, SchemaType, schema_draft_step::Action,
    schema_literal::Value,
};

const UNSUPPORTED: &str = "table_design.draft_unsupported";
const COMBINATION: &str = "table_design.draft_combination";

#[derive(Clone)]
pub(crate) struct Submission {
    pub target_name: String,
    pub baseline: Option<StructureBaseline>,
    pub action: Action,
}

#[derive(Clone)]
pub(crate) struct StructureBaseline {
    pub fingerprint: String,
    pub identity_evidence: String,
}

/// Identify a fresh logical baseline for a confirmed simple creating operation
/// when the original write session lost its readback. Anything outside the
/// fully represented shape waits for stronger evidence.
pub(crate) fn matches_plain_creation(
    snapshot: &ReadSnapshotResponse,
    expected: &SchemaCreateTable,
) -> bool {
    let observed = snapshot;
    if !expected.primary_key.is_empty()
        || !expected.unique_constraints.is_empty()
        || !observed.primary_key.is_empty()
        || !observed.indexes.is_empty()
        || !observed.constraints.is_empty()
        || !observed.dependencies.is_empty()
        || observed.columns.len() != expected.columns.len()
        || [
            "columns",
            "native_definition",
            "indexes",
            "primary_key",
            "constraints",
            "options",
        ]
        .iter()
        .any(|key| observed.coverage.get(*key) != Some(&(SchemaAvailability::Available as i32)))
        || observed
            .options
            .get("engine")
            .is_some_and(|engine| engine != "InnoDB")
        || ["create_options", "comment"].iter().any(|key| {
            observed
                .options
                .get(*key)
                .is_some_and(|value| !value.is_empty())
        })
    {
        return false;
    }
    let Some(capabilities) = observed.field_capabilities.as_ref() else {
        return false;
    };
    observed
        .columns
        .iter()
        .zip(&expected.columns)
        .all(|(actual, wanted)| {
            let (base_type, _) = super::split_declared_type(&actual.declared_type);
            wanted.default_value.is_none()
                && !wanted.identity
                && matches!(
                    SchemaType::try_from(wanted.r#type),
                    Ok(SchemaType::Integer | SchemaType::Bigint)
                )
                && wanted.length == 0
                && wanted.precision == 0
                && wanted.scale == 0
                && actual.name == wanted.name
                && actual.nullable == Some(wanted.nullable)
                && (actual.default_kind == SchemaDefaultKind::Absent as i32
                    || (wanted.nullable && actual.default_kind == SchemaDefaultKind::Null as i32))
                && capabilities.types.iter().any(|kind| {
                    kind.kind == wanted.r#type
                        && (kind.name.eq_ignore_ascii_case(base_type)
                            || kind
                                .aliases
                                .iter()
                                .any(|alias| alias.eq_ignore_ascii_case(base_type)))
                })
                && actual
                    .properties
                    .get("identity")
                    .is_some_and(|identity| identity == "false")
                && actual
                    .properties
                    .get("design_locked")
                    .is_none_or(|locked| locked == "false")
                && actual
                    .properties
                    .get("comment")
                    .is_none_or(String::is_empty)
        })
}

impl Draft {
    pub(crate) fn submission(&self) -> Result<Submission, &'static str> {
        if !self.dirty() || !self.can_submit() {
            return Err("table_design.no_changes");
        }
        let target_name = self.name().to_owned();
        validate_name(&target_name).map_err(|_| "table_design.draft_missing_name")?;
        if let Some(snapshot) = self.snapshot() {
            let action = self.existing_action()?;
            let capability = match action {
                Action::AddColumn(_) => "add_column",
                Action::DropColumn(_) => "drop_column",
                Action::RenameColumn(_) => "rename_column",
                Action::CreateIndex(_) => "create_index",
                Action::DropIndex(_) => "drop_index",
                _ => return Err(UNSUPPORTED),
            };
            match snapshot
                .actions
                .get(capability)
                .and_then(|action| SchemaAvailability::try_from(*action).ok())
            {
                Some(SchemaAvailability::Available) => {}
                Some(SchemaAvailability::PermissionDenied) => {
                    return Err("table_design.plan_permission");
                }
                Some(SchemaAvailability::Unsupported) => {
                    return Err("table_design.engine_unsupported");
                }
                Some(SchemaAvailability::NotImplemented) => {
                    return Err("table_design.plan_unsupported");
                }
                _ => return Err("table_design.plan_evidence"),
            }
            let identity_evidence = snapshot
                .identity_evidence
                .as_ref()
                .filter(|identity| !identity.is_empty() && !snapshot.fingerprint.is_empty())
                .ok_or("table_design.plan_evidence")?;
            return Ok(Submission {
                target_name,
                baseline: Some(StructureBaseline {
                    fingerprint: snapshot.fingerprint.clone(),
                    identity_evidence: identity_evidence.clone(),
                }),
                action,
            });
        }
        if self.fields().is_empty() {
            return Err("table_design.draft_missing_columns");
        }
        if self.state.options != self.original.options {
            return Err(UNSUPPORTED);
        }
        if self.state.indexes != self.original.indexes {
            return Err(COMBINATION);
        }
        let columns = self.fields().iter().map(column).collect::<Result<_, _>>()?;
        let mut primary = self
            .fields()
            .iter()
            .filter_map(|field| field.primary_key.map(|order| (order, field.name.clone())))
            .collect::<Vec<_>>();
        primary.sort_unstable_by_key(|(order, _)| *order);
        Ok(Submission {
            target_name,
            baseline: None,
            action: Action::CreateTable(SchemaCreateTable {
                columns,
                primary_key: primary.into_iter().map(|(_, name)| name).collect(),
                unique_constraints: self
                    .state
                    .constraints
                    .create_keys(self)
                    .map_err(|_| UNSUPPORTED)?,
            }),
        })
    }

    fn existing_action(&self) -> Result<Action, &'static str> {
        if self.state.options != self.original.options
            || self.state.constraints != self.original.constraints
            || self.state.name != self.original.name
        {
            return Err(UNSUPPORTED);
        }
        let mut actions = self
            .state
            .indexes
            .plan_changes(self, &self.original.indexes)
            .map_err(|_| UNSUPPORTED)?;
        let mut expected_order = Vec::new();
        for original in &self.original.fields {
            if let Some(field) = self.field(original.id) {
                let mut with_original_name = field.clone();
                with_original_name.name.clone_from(&original.name);
                if &with_original_name != original {
                    return Err(UNSUPPORTED);
                }
                if field.name != original.name {
                    actions.push(Action::RenameColumn(SchemaRenameColumn {
                        column_name: original.name.clone(),
                        new_name: field.name.clone(),
                    }));
                }
                expected_order.push(original.id);
            } else {
                actions.push(Action::DropColumn(original.name.clone()));
            }
        }
        for field in self.fields() {
            if self
                .original
                .fields
                .iter()
                .all(|original| original.id != field.id)
            {
                if field.primary_key.is_some() || field.identity == Some(true) {
                    return Err(UNSUPPORTED);
                }
                actions.push(Action::AddColumn(column(field)?));
                expected_order.push(field.id);
            }
        }
        if expected_order
            .into_iter()
            .ne(self.fields().iter().map(|field| field.id))
        {
            return Err(UNSUPPORTED);
        }
        if actions.len() != 1 {
            return Err(COMBINATION);
        }
        actions.pop().ok_or(COMBINATION)
    }
}

fn column(field: &Field) -> Result<SchemaDraftColumn, &'static str> {
    if field.character_set.is_some() || field.collation.is_some() || field.comment.is_some() {
        return Err(UNSUPPORTED);
    }
    let value = match &field.default {
        FieldDefault::Absent => None,
        FieldDefault::Null => Some(Value::NullValue(true)),
        FieldDefault::Constant(literal) => Some(match literal {
            Literal::Text(value) => Value::Text(value.clone()),
            Literal::Integer(value) => Value::Integer(*value),
            Literal::Decimal(value) => Value::Decimal(value.clone()),
            Literal::Boolean(value) => Value::Boolean(*value),
        }),
        FieldDefault::Unknown
        | FieldDefault::OriginalConstant(_)
        | FieldDefault::Expression(_)
        | FieldDefault::Native(_) => return Err(UNSUPPORTED),
    };
    Ok(SchemaDraftColumn {
        name: field.name.clone(),
        r#type: field.type_kind.ok_or(UNSUPPORTED)?,
        length: field.length.unwrap_or_default(),
        precision: field.precision.unwrap_or_default(),
        scale: field.scale.unwrap_or_default(),
        nullable: field.nullable.ok_or(UNSUPPORTED)?,
        default_value: value.map(|value| SchemaLiteral { value: Some(value) }),
        identity: field.identity == Some(true),
    })
}
