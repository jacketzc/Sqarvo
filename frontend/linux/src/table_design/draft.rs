//! Local table structure edits, with an immutable SchemaService snapshot.

mod submission;
pub(crate) use submission::{StructureBaseline, Submission, matches_plain_creation};

use super::constraints::{ConstraintEdit, Constraints};
use super::indexes::{IndexEdit, Indexes};
use super::options::{OptionEdit, Options};
use crate::l10n;
use crate::proto::services::v1::{
    ReadSnapshotResponse, SchemaAvailability, SchemaDefaultKind, SchemaFieldCapabilities,
    SchemaFieldType, SchemaType,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_FIELDS: usize = 512;
pub(super) const MAX_KEY_FIELDS: usize = 16;
const MAX_DRAFT_TEXT: usize = 1024 * 1024;
pub(super) const NAME_MAX_CHARS: i32 = 256;
pub(super) const VALUE_MAX_CHARS: i32 = 16 * 1024;
const MAX_UNDO_STEPS: usize = 100;
const MAX_UNDO_WORKSPACE_BYTES: usize = 8 * 1024 * 1024;
const MAX_UNDO_GLOBAL_BYTES: usize = 32 * 1024 * 1024;

pub(super) type FieldId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Literal {
    Text(String),
    Integer(i64),
    Decimal(String),
    Boolean(bool),
}

impl Literal {
    pub(super) fn input(&self) -> String {
        match self {
            Self::Text(value) | Self::Decimal(value) => value.clone(),
            Self::Integer(value) => value.to_string(),
            Self::Boolean(value) => value.to_string(),
        }
    }
}

/// Original default lexemes are opaque. User-entered constants retain their
/// own value types and never replace an original default implicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FieldDefault {
    Unknown,
    Absent,
    Null,
    OriginalConstant(String),
    Constant(Literal),
    Expression(String),
    Native(String),
}

impl FieldDefault {
    pub(super) fn display(&self) -> String {
        match self {
            Self::Unknown => l10n::t("table_design.default_unknown").to_owned(),
            Self::Absent => l10n::t("table_design.default_absent").to_owned(),
            Self::Null => l10n::t("table_design.default_null").to_owned(),
            Self::Expression(raw) if raw.is_empty() => {
                l10n::t("table_design.default_expression").to_owned()
            }
            Self::OriginalConstant(raw) | Self::Expression(raw) | Self::Native(raw) => raw.clone(),
            Self::Constant(Literal::Text(text)) => format!("'{}'", text.replace('\'', "''")),
            Self::Constant(value) => value.input(),
        }
    }

    fn from_snapshot(kind: i32, raw: Option<&str>) -> Self {
        match (SchemaDefaultKind::try_from(kind), raw) {
            (Ok(SchemaDefaultKind::Absent), _) => Self::Absent,
            (Ok(SchemaDefaultKind::Null), _) => Self::Null,
            (Ok(SchemaDefaultKind::Constant), Some(raw)) => Self::OriginalConstant(raw.to_owned()),
            (Ok(SchemaDefaultKind::Expression), Some(raw)) => Self::Expression(raw.to_owned()),
            (Ok(SchemaDefaultKind::Native), Some(raw)) => Self::Native(raw.to_owned()),
            _ => Self::Unknown,
        }
    }

    fn bytes(&self, capacity: bool) -> usize {
        match self {
            Self::OriginalConstant(raw)
            | Self::Constant(Literal::Text(raw) | Literal::Decimal(raw))
            | Self::Expression(raw)
            | Self::Native(raw) => string_bytes(raw, capacity),
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Field {
    pub(super) id: FieldId,
    pub(super) name: String,
    pub(super) declared_type: String,
    pub(super) type_kind: Option<i32>,
    pub(super) nullable: Option<bool>,
    pub(super) primary_key: Option<usize>,
    pub(super) identity: Option<bool>,
    identity_alias: bool,
    opaque_parameters: bool,
    pub(super) default: FieldDefault,
    pub(super) length: Option<u32>,
    pub(super) precision: Option<u32>,
    pub(super) scale: Option<u32>,
    pub(super) character_set: Option<String>,
    pub(super) collation: Option<String>,
    pub(super) comment: Option<String>,
    pub(super) locked: bool,
}

impl Field {
    fn text_bytes(&self, capacity: bool) -> usize {
        string_bytes(&self.name, capacity)
            + string_bytes(&self.declared_type, capacity)
            + self.default.bytes(capacity)
            + [&self.character_set, &self.collation, &self.comment]
                .into_iter()
                .flatten()
                .map(|text| string_bytes(text, capacity))
                .sum::<usize>()
    }
}

fn string_bytes(text: &String, capacity: bool) -> usize {
    if capacity {
        text.capacity()
    } else {
        text.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Property {
    Name,
    Type,
    Nullable,
    PrimaryKey,
    Identity,
    Default,
    DefaultExpression,
    Length,
    Precision,
    Scale,
    CharacterSet,
    Collation,
    Comment,
}

impl Property {
    fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Type => "type",
            Self::Nullable => "nullable",
            Self::PrimaryKey => "primary_key",
            Self::Identity => "identity",
            Self::Default => "default",
            Self::DefaultExpression => "default_expression",
            Self::Length => "length",
            Self::Precision => "precision",
            Self::Scale => "scale",
            Self::CharacterSet => "character_set",
            Self::Collation => "collation",
            Self::Comment => "comment",
        }
    }

    fn type_dependent(self) -> bool {
        matches!(
            self,
            Self::Identity
                | Self::Length
                | Self::Precision
                | Self::Scale
                | Self::CharacterSet
                | Self::Collation
        )
    }
}

#[derive(Clone, Debug)]
pub(super) enum FieldEdit {
    Name(String),
    Type(i32),
    Nullable(bool),
    PrimaryKey(Option<usize>),
    Identity(bool),
    Default(FieldDefault),
    Length(Option<u32>),
    Precision(Option<u32>),
    Scale(Option<u32>),
    CharacterSet(Option<String>),
    Collation(Option<String>),
    Comment(Option<String>),
}

impl FieldEdit {
    fn property(&self) -> Property {
        match self {
            Self::Name(_) => Property::Name,
            Self::Type(_) => Property::Type,
            Self::Nullable(_) => Property::Nullable,
            Self::PrimaryKey(_) => Property::PrimaryKey,
            Self::Identity(_) => Property::Identity,
            Self::Default(FieldDefault::Expression(_)) => Property::DefaultExpression,
            Self::Default(_) => Property::Default,
            Self::Length(_) => Property::Length,
            Self::Precision(_) => Property::Precision,
            Self::Scale(_) => Property::Scale,
            Self::CharacterSet(_) => Property::CharacterSet,
            Self::Collation(_) => Property::Collation,
            Self::Comment(_) => Property::Comment,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DraftError {
    ReadOnly,
    Stale,
    Invalid,
    Duplicate,
    Limit,
    Dependency,
    OpaqueDependency,
}

impl DraftError {
    pub(super) fn message(self) -> &'static str {
        l10n::t(match self {
            Self::ReadOnly => "table_design.error_read_only",
            Self::Stale => "table_design.error_stale",
            Self::Invalid => "table_design.error_invalid",
            Self::Duplicate => "table_design.error_duplicate",
            Self::Limit => "table_design.error_limit",
            Self::Dependency => "table_design.error_dependency",
            Self::OpaqueDependency => "table_design.error_opaque_dependency",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct DraftState {
    name: String,
    fields: Vec<Field>,
    indexes: Indexes,
    constraints: Constraints,
    options: Options,
}

impl DraftState {
    fn text_bytes(&self, capacity: bool) -> usize {
        string_bytes(&self.name, capacity)
            + self
                .fields
                .iter()
                .map(|field| field.text_bytes(capacity))
                .sum::<usize>()
            + self.indexes.bytes(capacity)
            + self.constraints.bytes(capacity)
            + self.options.bytes(capacity)
    }

    fn undo_bytes(&self) -> usize {
        size_of::<UndoEntry>() + self.text_bytes(true) + self.fields.capacity() * size_of::<Field>()
    }
}

struct UndoEntry {
    owner: u64,
    before: DraftState,
    bytes: usize,
}

#[derive(Default)]
struct UndoJournal {
    entries: VecDeque<UndoEntry>,
    bytes: usize,
}

impl UndoJournal {
    fn remove(&mut self, index: usize) -> Option<UndoEntry> {
        let entry = self.entries.remove(index)?;
        self.bytes -= entry.bytes;
        Some(entry)
    }

    fn push(&mut self, owner: u64, before: DraftState) {
        let bytes = before.undo_bytes();
        debug_assert!(bytes <= MAX_UNDO_WORKSPACE_BYTES);
        let (mut count, mut local_bytes) = self
            .entries
            .iter()
            .filter(|entry| entry.owner == owner)
            .fold((0, 0), |(count, bytes), entry| {
                (count + 1, bytes + entry.bytes)
            });
        while count >= MAX_UNDO_STEPS || local_bytes + bytes > MAX_UNDO_WORKSPACE_BYTES {
            let Some(index) = self.entries.iter().position(|entry| entry.owner == owner) else {
                break;
            };
            if let Some(entry) = self.remove(index) {
                count -= 1;
                local_bytes -= entry.bytes;
            }
        }
        while self.bytes + bytes > MAX_UNDO_GLOBAL_BYTES {
            self.remove(0);
        }
        self.bytes += bytes;
        self.entries.push_back(UndoEntry {
            owner,
            before,
            bytes,
        });
    }
}

thread_local! {
    static UNDO: RefCell<UndoJournal> = RefCell::new(UndoJournal::default());
}

static NEXT_DRAFT: AtomicU64 = AtomicU64::new(1);

/// Each page owns its draft. Undo affects only this page and is bounded across
/// all designer pages. A field ID is never reassigned, including after Undo.
pub(crate) struct Draft {
    owner: u64,
    next_field: FieldId,
    original_snapshot: Option<ReadSnapshotResponse>,
    mysql_snapshot: bool,
    capabilities: SchemaFieldCapabilities,
    original: DraftState,
    state: DraftState,
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = UNDO.try_with(|journal| {
            let mut journal = journal.borrow_mut();
            journal.entries.retain(|entry| entry.owner != self.owner);
            journal.bytes = journal.entries.iter().map(|entry| entry.bytes).sum();
        });
    }
}

impl Draft {
    pub(crate) fn new(table_name: String, capabilities: Option<SchemaFieldCapabilities>) -> Self {
        Self::build(
            DraftState {
                name: table_name,
                fields: Vec::new(),
                indexes: Indexes::default(),
                constraints: Constraints::default(),
                options: Options::default(),
            },
            None,
            capabilities,
            false,
        )
    }

    pub(crate) fn from_snapshot(snapshot: ReadSnapshotResponse, driver: Option<&str>) -> Self {
        let capabilities = snapshot.field_capabilities.clone();
        let types = capabilities
            .as_ref()
            .map_or(&[][..], |capabilities| capabilities.types.as_slice());
        let fields: Vec<_> = snapshot
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let (data_type, params) = split_declared_type(&column.declared_type);
                let kind = types.iter().find(|spec| {
                    spec.name.eq_ignore_ascii_case(data_type)
                        || spec
                            .aliases
                            .iter()
                            .any(|alias| alias.eq_ignore_ascii_case(data_type))
                });
                let default = FieldDefault::from_snapshot(
                    column.default_kind,
                    column.default_text.as_deref(),
                );
                let properties = &column.properties;
                let number = |key: &str| properties.get(key).and_then(|raw| raw.parse().ok());
                let type_supports = |property: Property| {
                    kind.is_some_and(|spec| has_property(&spec.editable_properties, property))
                };
                let supported_parameters = if type_supports(Property::Scale) {
                    2
                } else if type_supports(Property::Length) || type_supports(Property::Precision) {
                    1
                } else {
                    0
                };
                Field {
                    id: (index + 1) as FieldId,
                    name: column.name.clone(),
                    declared_type: column.declared_type.clone(),
                    type_kind: kind.map(|spec| spec.kind),
                    nullable: column.nullable,
                    primary_key: snapshot
                        .primary_key
                        .iter()
                        .position(|key| key.eq_ignore_ascii_case(&column.name))
                        .map(|index| index + 1),
                    identity: properties.get("identity").and_then(|raw| raw.parse().ok()),
                    identity_alias: properties
                        .get("identity_alias")
                        .is_some_and(|raw| raw == "true"),
                    opaque_parameters: params.len() > supported_parameters,
                    locked: kind.is_none()
                        || column.nullable.is_none()
                        || default == FieldDefault::Unknown
                        || properties
                            .get("design_locked")
                            .is_none_or(|raw| raw != "false"),
                    default,
                    length: number("character_length").or_else(|| {
                        type_supports(Property::Length)
                            .then(|| params.first().copied())
                            .flatten()
                    }),
                    precision: number("numeric_precision").or_else(|| {
                        type_supports(Property::Precision)
                            .then(|| params.first().copied())
                            .flatten()
                    }),
                    scale: number("numeric_scale").or_else(|| {
                        type_supports(Property::Scale)
                            .then(|| params.get(1).copied())
                            .flatten()
                    }),
                    character_set: properties.get("character_set").cloned(),
                    collation: properties.get("collation").cloned(),
                    comment: properties.get("comment").cloned(),
                }
            })
            .collect();
        let name = snapshot
            .target
            .as_ref()
            .map_or_else(String::new, |target| target.name.clone());
        let resolve = |name: &str| {
            fields
                .iter()
                .find(|field| field.name.eq_ignore_ascii_case(name))
                .map(|field| field.id)
        };
        let indexes = Indexes::from_snapshot(&snapshot, &resolve);
        let constraints = Constraints::from_snapshot(&snapshot, &resolve);
        let options = Options::from_snapshot(&snapshot);
        Self::build(
            DraftState {
                name,
                fields,
                indexes,
                constraints,
                options,
            },
            Some(snapshot),
            capabilities,
            driver == Some("mysql"),
        )
    }

    fn build(
        state: DraftState,
        original_snapshot: Option<ReadSnapshotResponse>,
        capabilities: Option<SchemaFieldCapabilities>,
        mysql_snapshot: bool,
    ) -> Self {
        let mut capabilities = capabilities.unwrap_or(SchemaFieldCapabilities {
            read_only: true,
            ..Default::default()
        });
        capabilities.types.retain(|spec| {
            !spec.name.is_empty()
                && SchemaType::try_from(spec.kind).is_ok_and(|kind| kind != SchemaType::Unspecified)
        });
        let next_field = state.fields.len() as FieldId + 1;
        Self {
            owner: NEXT_DRAFT.fetch_add(1, Ordering::Relaxed),
            next_field,
            original_snapshot,
            mysql_snapshot,
            capabilities,
            original: state.clone(),
            state,
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.state.name
    }

    pub(super) fn read_only(&self) -> bool {
        self.capabilities.read_only
            || self.capabilities.types.is_empty()
            || self.original_snapshot.as_ref().is_some_and(|snapshot| {
                !snapshot.exists
                    || snapshot.coverage.get("columns")
                        != Some(&(SchemaAvailability::Available as i32))
            })
    }

    pub(super) fn can_rename_table(&self) -> bool {
        self.original_snapshot.is_none() && !self.read_only()
    }

    pub(super) fn dirty(&self) -> bool {
        self.state != self.original
    }

    pub(super) fn can_undo(&self) -> bool {
        UNDO.with(|journal| {
            journal
                .borrow()
                .entries
                .iter()
                .any(|entry| entry.owner == self.owner)
        })
    }

    pub(super) fn undo(&mut self) -> bool {
        let before = UNDO.with(|journal| {
            let mut journal = journal.borrow_mut();
            let index = journal
                .entries
                .iter()
                .rposition(|entry| entry.owner == self.owner)?;
            journal.remove(index).map(|entry| entry.before)
        });
        if let Some(before) = before {
            self.state = before;
            true
        } else {
            false
        }
    }

    fn apply(&mut self, next: DraftState) -> Result<bool, DraftError> {
        if next == self.state {
            return Ok(false);
        }
        // An already-full trusted snapshot must remain readable and may be
        // edited without exceeding its original footprint.
        let text_limit = MAX_DRAFT_TEXT.max(self.original.text_bytes(false));
        if next.text_bytes(false) > text_limit
            || next.fields.len() > MAX_FIELDS
            || self.state.undo_bytes() > MAX_UNDO_WORKSPACE_BYTES
            || next.undo_bytes() > MAX_UNDO_WORKSPACE_BYTES
        {
            return Err(DraftError::Limit);
        }
        if self
            .state
            .fields
            .iter()
            .filter(|field| field.locked)
            .any(|old| next.fields.iter().find(|field| field.id == old.id) != Some(old))
        {
            return Err(DraftError::ReadOnly);
        }
        let before = std::mem::replace(&mut self.state, next);
        UNDO.with(|journal| journal.borrow_mut().push(self.owner, before));
        Ok(true)
    }

    pub(super) fn fields(&self) -> &[Field] {
        &self.state.fields
    }

    pub(super) fn indexes(&self) -> &Indexes {
        &self.state.indexes
    }

    pub(super) fn constraints(&self) -> &Constraints {
        &self.state.constraints
    }

    pub(super) fn options(&self) -> &Options {
        &self.state.options
    }

    pub(super) fn snapshot(&self) -> Option<&ReadSnapshotResponse> {
        self.original_snapshot.as_ref()
    }

    pub(super) fn mysql_snapshot(&self) -> bool {
        self.mysql_snapshot
    }

    pub(super) fn mysql_action_available(&self, action: &str) -> bool {
        self.mysql_snapshot
            && self.snapshot().is_some_and(|snapshot| {
                snapshot.actions.get(action) == Some(&(SchemaAvailability::Available as i32))
            })
    }

    pub(super) fn mysql_index_can_reference(&self, field: &Field) -> bool {
        self.mysql_action_available("create_index")
            && field.type_kind.is_some()
            && !field.opaque_parameters
    }

    pub(super) fn can_submit(&self) -> bool {
        !self.read_only() || self.mysql_action_available("create_index")
    }

    pub(super) fn coverage_available(&self, group: &str) -> bool {
        self.snapshot().is_none_or(|snapshot| {
            snapshot.coverage.get(group) == Some(&(SchemaAvailability::Available as i32))
        })
    }

    pub(super) fn structure_capability(&self, capability: &str) -> bool {
        self.capabilities
            .structure_capabilities
            .iter()
            .any(|key| key == capability)
    }

    pub(super) fn edit_index(&mut self, edit: IndexEdit) -> Result<bool, DraftError> {
        let mut next = self.state.clone();
        next.indexes.edit(edit, self)?;
        self.apply(next)
    }

    pub(super) fn edit_constraint(&mut self, edit: ConstraintEdit) -> Result<bool, DraftError> {
        let mut next = self.state.clone();
        match edit {
            ConstraintEdit::PrimaryKey(ids) => self.set_primary_key(&mut next.fields, &ids)?,
            edit => next.constraints.edit(edit, self)?,
        }
        self.apply(next)
    }

    pub(super) fn edit_option(&mut self, edit: OptionEdit) -> Result<bool, DraftError> {
        let mut next = self.state.clone();
        next.options.edit(edit, self)?;
        self.apply(next)
    }

    fn position(&self, id: FieldId) -> Option<usize> {
        self.fields().iter().position(|field| field.id == id)
    }

    pub(super) fn field(&self, id: FieldId) -> Option<&Field> {
        self.fields().iter().find(|field| field.id == id)
    }

    pub(super) fn types(&self) -> &[SchemaFieldType] {
        &self.capabilities.types
    }

    pub(super) fn can_edit_name(&self, id: FieldId) -> bool {
        self.can_edit(id, Property::Name)
    }

    pub(super) fn can_edit(&self, id: FieldId, property: Property) -> bool {
        if self.read_only() {
            return false;
        }
        let Some(field) = self.field(id) else {
            return false;
        };
        if field.locked || self.property_dependency(id, property).is_some() {
            return false;
        }
        let allowed = has_property(&self.capabilities.editable_properties, property);
        match property {
            Property::PrimaryKey => {
                allowed
                    && self.can_set_primary_key()
                    && self.primary_key_count() <= MAX_KEY_FIELDS
                    && self.key_field(field)
            }
            Property::Nullable if field.identity_alias => false,
            Property::Type => {
                !field.identity_alias
                    && !field.opaque_parameters
                    && !matches!(
                        field.default,
                        FieldDefault::Unknown
                            | FieldDefault::Native(_)
                            | FieldDefault::Expression(_)
                    )
            }
            Property::Default | Property::DefaultExpression => {
                allowed
                    && !matches!(
                        field.default,
                        FieldDefault::Unknown | FieldDefault::Native(_)
                    )
            }
            Property::Length | Property::Precision | Property::Scale if field.opaque_parameters => {
                false
            }
            _ if property.type_dependent() => {
                allowed
                    && self.types().iter().any(|spec| {
                        Some(spec.kind) == field.type_kind
                            && has_property(&spec.editable_properties, property)
                    })
            }
            _ => allowed,
        }
    }

    /// An engine can report effective NULL without its original declaration.
    pub(super) fn unknown_default_origin(&self, id: FieldId) -> bool {
        self.original_snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.coverage.get("default_declaration_origin")
                == Some(&(SchemaAvailability::Unknown as i32))
        }) && self
            .field(id)
            .is_some_and(|field| field.default == FieldDefault::Null)
            && self
                .original
                .fields
                .iter()
                .any(|field| field.id == id && field.default == FieldDefault::Null)
    }

    /// Snapshot property text is always read from the original row incarnation,
    /// including when the draft field has been renamed.
    pub(super) fn native_attributes(&self, id: FieldId) -> Option<Vec<(&str, &str)>> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        let source = self.original_snapshot.as_ref()?.columns.get(index)?;
        let mut attributes: Vec<_> = source
            .properties
            .iter()
            .filter(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "design_locked"
                        | "identity"
                        | "identity_alias"
                        | "sqlite.autoincrement"
                        | "collation"
                        | "character_set"
                        | "comment"
                        | "character_length"
                        | "numeric_precision"
                        | "numeric_scale"
                )
            })
            .filter(|(key, value)| {
                !value.is_empty()
                    && !matches!(
                        (key.as_str(), value.as_str()),
                        ("sqlite.column_kind", "none")
                            | ("is_generated", "NEVER")
                            | ("sqlite.rowid_alias", "false")
                    )
            })
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        attributes.sort_unstable_by_key(|(name, _)| *name);
        Some(attributes)
    }

    pub(super) fn rename_table(&mut self, name: String) -> Result<bool, DraftError> {
        if !self.can_rename_table() {
            return Err(DraftError::ReadOnly);
        }
        validate_name(&name)?;
        let mut next = self.state.clone();
        next.name = name;
        self.apply(next)
    }

    pub(super) fn can_add(&self) -> bool {
        !self.read_only() && self.fields().len() < MAX_FIELDS
    }

    pub(super) fn add(&mut self) -> Result<FieldId, DraftError> {
        if self.read_only() {
            return Err(DraftError::ReadOnly);
        }
        if !self.can_add() {
            return Err(DraftError::Limit);
        }
        let spec = self.types().first().ok_or(DraftError::ReadOnly)?;
        let id = self.next_field;
        let name = (1..=MAX_FIELDS + 1)
            .map(|suffix| format!("field_{suffix}"))
            .find(|name| !self.name_in_use(name, id))
            .ok_or(DraftError::Limit)?;
        let mut next = self.state.clone();
        next.fields.push(Field {
            id,
            name,
            declared_type: spec.name.clone(),
            type_kind: Some(spec.kind),
            nullable: Some(true),
            primary_key: None,
            identity: Some(false),
            identity_alias: false,
            opaque_parameters: false,
            default: FieldDefault::Absent,
            length: None,
            precision: None,
            scale: None,
            character_set: None,
            collation: None,
            comment: None,
            locked: false,
        });
        self.apply(next)?;
        self.next_field += 1;
        Ok(id)
    }

    pub(super) fn can_remove(&self, id: FieldId) -> bool {
        !self.read_only()
            && self
                .field(id)
                .is_some_and(|field| !field.locked && !field.identity_alias)
            && self.field_dependency(id).is_none()
            && !self.opaque_field_dependencies()
    }

    pub(super) fn remove(&mut self, id: FieldId) -> Result<bool, DraftError> {
        let index = self.position(id).ok_or(DraftError::Stale)?;
        if self.field_dependency(id).is_some()
            && !self.fields()[index].locked
            && !self.fields()[index].identity_alias
        {
            return Err(DraftError::Dependency);
        }
        if !self.can_remove(id) {
            return Err(DraftError::ReadOnly);
        }
        let mut next = self.state.clone();
        next.fields.remove(index);
        self.apply(next)
    }

    fn field_dependency(&self, id: FieldId) -> Option<&str> {
        if self
            .field(id)
            .is_some_and(|field| field.primary_key.is_some())
        {
            Some(l10n::t("table_design.primary_key"))
        } else {
            self.indexes()
                .dependency(id)
                .or_else(|| self.constraints().dependency(id))
        }
    }

    pub(super) fn remove_dependency_message(&self, id: FieldId) -> Option<String> {
        if let Some(structure) = self.field_dependency(id) {
            Some(l10n::tf(
                "table_design.remove_dependency",
                &[("structure", structure.to_owned())],
            ))
        } else if self.opaque_field_dependencies() {
            Some(DraftError::OpaqueDependency.message().to_owned())
        } else {
            None
        }
    }

    fn opaque_field_dependencies(&self) -> bool {
        self.snapshot().is_some_and(|snapshot| {
            !self.coverage_available("dependencies")
                || !self.coverage_available("indexes")
                || !self.coverage_available("constraints")
                || !self.coverage_available("primary_key")
                || !snapshot.dependencies.is_empty()
                || snapshot.primary_key.len()
                    != self
                        .original
                        .fields
                        .iter()
                        .filter(|field| field.primary_key.is_some())
                        .count()
                || snapshot.columns.iter().any(|column| {
                    column.properties.contains_key("generation_expression")
                        || column
                            .properties
                            .get("sqlite.column_kind")
                            .is_some_and(|kind| kind != "none")
                        || column
                            .properties
                            .get("is_generated")
                            .is_some_and(|kind| kind != "NEVER")
                })
        }) || self.indexes().opaque()
            || self.constraints().opaque()
    }

    pub(super) fn property_dependency(
        &self,
        id: FieldId,
        property: Property,
    ) -> Option<DraftError> {
        match property {
            Property::Name
            | Property::Type
            | Property::Length
            | Property::Precision
            | Property::Scale
            | Property::CharacterSet
            | Property::Collation => {
                if self.opaque_field_dependencies() {
                    Some(DraftError::OpaqueDependency)
                } else if property != Property::Name && self.field_dependency(id).is_some() {
                    Some(DraftError::Dependency)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub(super) fn can_set_primary_key(&self) -> bool {
        !self.read_only()
            && self.structure_capability("constraint.primary_key")
            && !self.opaque_field_dependencies()
            && !self.constraints().protects_primary_key()
            && !self.snapshot().is_some_and(|snapshot| {
                snapshot
                    .options
                    .get("sqlite.without_rowid")
                    .is_some_and(|value| value == "true")
            })
            && !self
                .fields()
                .iter()
                .any(|field| field.identity_alias || (field.primary_key.is_some() && field.locked))
    }

    pub(super) fn key_field(&self, field: &Field) -> bool {
        !field.locked
            && (!self.structure_capability("constraint.key_requires_indexable_type")
                || !matches!(
                    field
                        .type_kind
                        .and_then(|kind| SchemaType::try_from(kind).ok()),
                    Some(SchemaType::Blob | SchemaType::Text)
                ))
    }

    fn set_primary_key(&self, fields: &mut [Field], ids: &[FieldId]) -> Result<(), DraftError> {
        if !self.can_set_primary_key() {
            return Err(DraftError::ReadOnly);
        }
        if ids.len() > MAX_KEY_FIELDS {
            return Err(DraftError::Limit);
        }
        for (order, id) in ids.iter().enumerate() {
            if ids[..order].contains(id)
                || !self.field(*id).is_some_and(|field| self.key_field(field))
            {
                return Err(DraftError::Invalid);
            }
        }
        assign_primary_key(fields, ids);
        Ok(())
    }

    fn move_positions(&self, id: FieldId, offset: i32) -> Option<(usize, usize)> {
        if self.read_only() || !matches!(offset, -1 | 1) {
            return None;
        }
        let from = self.position(id)?;
        let to = from.checked_add_signed(offset as isize)?;
        (!self.fields()[from].locked && !self.fields().get(to)?.locked).then_some((from, to))
    }

    pub(super) fn can_move(&self, id: FieldId, offset: i32) -> bool {
        self.move_positions(id, offset).is_some()
    }

    pub(super) fn move_field(&mut self, id: FieldId, offset: i32) -> Result<bool, DraftError> {
        let (from, to) = self
            .move_positions(id, offset)
            .ok_or(DraftError::ReadOnly)?;
        let mut next = self.state.clone();
        next.fields.swap(from, to);
        self.apply(next)
    }

    pub(super) fn primary_key_count(&self) -> usize {
        self.fields()
            .iter()
            .filter(|field| field.primary_key.is_some())
            .count()
    }

    fn name_in_use(&self, name: &str, except: FieldId) -> bool {
        self.fields()
            .iter()
            .any(|field| field.id != except && field.name.eq_ignore_ascii_case(name))
    }

    pub(super) fn edit(&mut self, id: FieldId, edit: FieldEdit) -> Result<bool, DraftError> {
        let index = self.position(id).ok_or(DraftError::Stale)?;
        if !self.read_only()
            && !self.fields()[index].locked
            && let Some(error) = self.property_dependency(id, edit.property())
        {
            return Err(error);
        }
        if !self.can_edit(id, edit.property()) {
            return Err(DraftError::ReadOnly);
        }
        let mut next = self.state.clone();
        let field = &mut next.fields[index];
        match edit {
            FieldEdit::Name(name) => {
                validate_name(&name)?;
                if self.name_in_use(&name, id) {
                    return Err(DraftError::Duplicate);
                }
                field.name = name;
            }
            FieldEdit::Type(kind) => {
                if field.type_kind == Some(kind) {
                    return Ok(false);
                }
                let spec = self
                    .types()
                    .iter()
                    .find(|spec| spec.kind == kind)
                    .ok_or(DraftError::Invalid)?;
                if field.identity == Some(true)
                    && !has_property(&spec.editable_properties, Property::Identity)
                {
                    return Err(DraftError::Invalid);
                }
                for property in [Property::CharacterSet, Property::Collation] {
                    let value = match property {
                        Property::CharacterSet => &field.character_set,
                        _ => &field.collation,
                    };
                    if value.is_some()
                        && self.can_edit(id, property)
                        && !has_property(&spec.editable_properties, property)
                    {
                        return Err(DraftError::Invalid);
                    }
                }
                field.type_kind = Some(kind);
                field.declared_type = spec.name.clone();
                field.length = None;
                field.precision = None;
                field.scale = None;
            }
            FieldEdit::Nullable(nullable) => field.nullable = Some(nullable),
            FieldEdit::PrimaryKey(key_position) => {
                let ids = update_primary_key(&next.fields, id, key_position)?;
                self.set_primary_key(&mut next.fields, &ids)?;
            }
            FieldEdit::Identity(identity) => field.identity = Some(identity),
            FieldEdit::Default(value) => {
                validate_default(&value)?;
                field.default = value;
            }
            FieldEdit::Length(length) => {
                if length == Some(0) {
                    return Err(DraftError::Invalid);
                }
                field.length = length;
                update_declared_type(self.types(), field);
            }
            FieldEdit::Precision(precision) => {
                validate_precision(precision, field.scale)?;
                field.precision = precision;
                update_declared_type(self.types(), field);
            }
            FieldEdit::Scale(scale) => {
                validate_precision(field.precision, scale)?;
                field.scale = scale;
                update_declared_type(self.types(), field);
            }
            FieldEdit::CharacterSet(value) => field.character_set = validate_text(value)?,
            FieldEdit::Collation(value) => field.collation = validate_text(value)?,
            FieldEdit::Comment(value) => field.comment = validate_text(value)?,
        }
        self.apply(next)
    }
}

fn has_property(keys: &[String], property: Property) -> bool {
    keys.iter().any(|key| key == property.key())
}

/// A capability matches exact native type aliases and an optional unsigned
/// parameter list. Modifiers and unrecognized declarations stay opaque.
fn split_declared_type(raw: &str) -> (&str, Vec<u32>) {
    let raw = raw.trim();
    let Some((base, parameters)) = raw.split_once('(') else {
        return (raw, Vec::new());
    };
    let Some(parameters) = parameters.strip_suffix(')') else {
        return (raw, Vec::new());
    };
    let numbers = parameters
        .split(',')
        .map(|value| value.trim().parse::<u32>())
        .collect::<Result<Vec<_>, _>>();
    match numbers {
        Ok(numbers) if numbers.len() <= 2 => (base.trim_end(), numbers),
        _ => (raw, Vec::new()),
    }
}

fn update_declared_type(types: &[SchemaFieldType], field: &mut Field) {
    let Some(spec) = types.iter().find(|spec| Some(spec.kind) == field.type_kind) else {
        return;
    };
    // Keep the original alias when a supported parameter alone is edited.
    let (base, _) = split_declared_type(&field.declared_type);
    let base = if base.is_empty() { &spec.name } else { base };
    field.declared_type = match (field.length.or(field.precision), field.scale) {
        (Some(size), Some(scale)) => format!("{base}({size},{scale})"),
        (Some(size), None) => format!("{base}({size})"),
        (None, _) => base.to_owned(),
    };
}

fn update_primary_key(
    fields: &[Field],
    id: FieldId,
    key_position: Option<usize>,
) -> Result<Vec<FieldId>, DraftError> {
    let mut keys: Vec<_> = fields
        .iter()
        .filter_map(|field| field.primary_key.map(|order| (order, field.id)))
        .collect();
    keys.sort_unstable();
    let mut ids: Vec<_> = keys.into_iter().map(|(_, id)| id).collect();
    ids.retain(|key| *key != id);
    if let Some(position) = key_position {
        if position == 0 || position > ids.len() + 1 {
            return Err(DraftError::Invalid);
        }
        ids.insert(position - 1, id);
    }
    Ok(ids)
}

fn assign_primary_key(fields: &mut [Field], ids: &[FieldId]) {
    for field in fields {
        field.primary_key = ids
            .iter()
            .position(|key| *key == field.id)
            .map(|index| index + 1);
    }
}

pub(crate) fn validate_name(name: &str) -> Result<(), DraftError> {
    if name.trim().is_empty()
        || name.contains('\0')
        || name.chars().count() > NAME_MAX_CHARS as usize
    {
        return Err(DraftError::Invalid);
    }
    Ok(())
}

fn valid_text(value: &str) -> bool {
    !value.contains('\0') && value.chars().count() <= VALUE_MAX_CHARS as usize
}

fn validate_text(value: Option<String>) -> Result<Option<String>, DraftError> {
    if value.as_deref().is_none_or(valid_text) {
        Ok(value)
    } else {
        Err(DraftError::Invalid)
    }
}

fn validate_precision(precision: Option<u32>, scale: Option<u32>) -> Result<(), DraftError> {
    if precision == Some(0) || scale.is_some_and(|scale| precision.is_none_or(|n| scale > n)) {
        Err(DraftError::Invalid)
    } else {
        Ok(())
    }
}

fn validate_default(value: &FieldDefault) -> Result<(), DraftError> {
    let valid = match value {
        FieldDefault::Absent | FieldDefault::Null => true,
        FieldDefault::Constant(Literal::Integer(_) | Literal::Boolean(_)) => true,
        FieldDefault::Constant(Literal::Text(text)) => valid_text(text),
        FieldDefault::Constant(Literal::Decimal(text)) => {
            let unsigned = text.strip_prefix('-').unwrap_or(text);
            valid_text(text)
                && unsigned.split_once('.').is_some_and(|(integer, fraction)| {
                    [integer, fraction].into_iter().all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
                })
        }
        FieldDefault::Expression(text) => valid_text(text),
        FieldDefault::Unknown | FieldDefault::Native(_) | FieldDefault::OriginalConstant(_) => {
            false
        }
    };
    if valid {
        Ok(())
    } else {
        Err(DraftError::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::services::v1::{SchemaColumn, SchemaTarget};

    fn capabilities() -> SchemaFieldCapabilities {
        SchemaFieldCapabilities {
            types: [
                (
                    SchemaType::Integer,
                    "INTEGER",
                    &["INT"][..],
                    &["identity"][..],
                ),
                (
                    SchemaType::Varchar,
                    "VARCHAR",
                    &[],
                    &["length", "collation"],
                ),
                (SchemaType::Decimal, "DECIMAL", &[], &["precision", "scale"]),
            ]
            .into_iter()
            .map(|(kind, name, aliases, editable)| SchemaFieldType {
                kind: kind as i32,
                name: name.to_owned(),
                aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
                editable_properties: editable.iter().map(|key| (*key).to_owned()).collect(),
            })
            .collect(),
            editable_properties: [
                "name",
                "nullable",
                "primary_key",
                "identity",
                "default",
                "default_expression",
                "length",
                "precision",
                "scale",
                "comment",
                "collation",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            structure_capabilities: vec!["constraint.primary_key".to_owned()],
            read_only: false,
        }
    }

    fn column(name: &str, declared_type: &str, default_kind: SchemaDefaultKind) -> SchemaColumn {
        SchemaColumn {
            name: name.to_owned(),
            declared_type: declared_type.to_owned(),
            nullable: Some(true),
            default_kind: default_kind as i32,
            properties: [
                ("identity".to_owned(), "false".to_owned()),
                ("design_locked".to_owned(), "false".to_owned()),
            ]
            .into(),
            ..Default::default()
        }
    }

    fn snapshot(columns: Vec<SchemaColumn>) -> ReadSnapshotResponse {
        ReadSnapshotResponse {
            snapshot_id: "opaque".to_owned(),
            fingerprint: "fingerprint".to_owned(),
            target: Some(SchemaTarget {
                name: "original".to_owned(),
                ..Default::default()
            }),
            exists: true,
            columns,
            coverage: [
                "columns",
                "dependencies",
                "indexes",
                "constraints",
                "primary_key",
            ]
            .into_iter()
            .map(|group| (group.to_owned(), SchemaAvailability::Available as i32))
            .collect(),
            native_definition: Some("native definition".to_owned()),
            field_capabilities: Some(capabilities()),
            ..Default::default()
        }
    }

    #[test]
    fn keeps_normalized_and_native_defaults_distinct() {
        let mut columns = vec![
            column("absent", "INTEGER", SchemaDefaultKind::Absent),
            column("null", "INTEGER", SchemaDefaultKind::Null),
            column("literal", "VARCHAR(20)", SchemaDefaultKind::Constant),
            column("expr", "INTEGER", SchemaDefaultKind::Expression),
            column("unknown", "INTEGER", SchemaDefaultKind::Unknown),
            column("native", "INTEGER", SchemaDefaultKind::Native),
        ];
        columns[2].default_text = Some("''".to_owned());
        columns[3].default_text = Some("CURRENT_TIMESTAMP()".to_owned());
        columns[5].default_text = Some("\"legacy\"".to_owned());
        let baseline = snapshot(columns);
        let mut draft = Draft::from_snapshot(baseline.clone(), None);
        assert_eq!(
            draft
                .fields()
                .iter()
                .map(|field| field.default.clone())
                .collect::<Vec<_>>(),
            [
                FieldDefault::Absent,
                FieldDefault::Null,
                FieldDefault::OriginalConstant("''".to_owned()),
                FieldDefault::Expression("CURRENT_TIMESTAMP()".to_owned()),
                FieldDefault::Unknown,
                FieldDefault::Native("\"legacy\"".to_owned()),
            ],
        );
        let typed_text = FieldDefault::Constant(Literal::Text("NULL".to_owned()));
        assert_ne!(typed_text.display(), FieldDefault::Null.display());
        assert!(
            draft
                .edit(1, FieldEdit::Default(typed_text.clone()))
                .unwrap()
        );
        assert_eq!(draft.fields()[0].default, typed_text);
        assert!(draft.undo());
        assert!(!draft.dirty());
        assert_eq!(
            draft.edit(6, FieldEdit::Default(FieldDefault::Absent)),
            Err(DraftError::ReadOnly)
        );
        assert_eq!(draft.original_snapshot, Some(baseline));
    }

    #[test]
    fn exposes_driver_specific_properties_and_preserves_declared_alias() {
        let mut settings = capabilities();
        settings
            .editable_properties
            .retain(|key| key != "identity" && key != "comment");
        let mut draft = Draft::new("demo".to_owned(), Some(settings));
        let id = draft.add().unwrap();
        assert!(!draft.can_edit(id, Property::Identity));
        assert!(!draft.can_edit(id, Property::Comment));
        assert!(!draft.can_edit(id, Property::Length));
        assert!(
            draft
                .edit(id, FieldEdit::Type(SchemaType::Varchar as i32))
                .unwrap()
        );
        assert!(draft.can_edit(id, Property::Length));
        assert!(draft.can_edit(id, Property::Collation));
        assert!(draft.edit(id, FieldEdit::Length(Some(64))).unwrap());
        assert_eq!(draft.fields()[0].declared_type, "VARCHAR(64)");
        assert_eq!(
            draft.edit(id, FieldEdit::Precision(Some(9))),
            Err(DraftError::ReadOnly)
        );
        assert_eq!(
            draft.edit(id, FieldEdit::Length(Some(0))),
            Err(DraftError::Invalid)
        );
        assert!(draft.undo());
        assert_eq!(draft.fields()[0].declared_type, "VARCHAR");

        let mut draft = Draft::from_snapshot(
            snapshot(vec![column(
                "value",
                "DeCiMaL(9, 3)",
                SchemaDefaultKind::Absent,
            )]),
            None,
        );
        assert_eq!(draft.fields()[0].scale, Some(3));
        assert_eq!(
            draft.edit(1, FieldEdit::Precision(Some(2))),
            Err(DraftError::Invalid)
        );
        assert!(!draft.dirty());
        assert!(draft.edit(1, FieldEdit::Scale(Some(4))).unwrap());
        assert_eq!(draft.fields()[0].declared_type, "DeCiMaL(9,4)");
        assert!(draft.undo());
        assert_eq!(draft.fields()[0].declared_type, "DeCiMaL(9, 3)");
    }

    #[test]
    fn keeps_generated_unknown_and_rowid_alias_structures_protected() {
        let mut baseline = snapshot(vec![
            column("source", "INT(11)", SchemaDefaultKind::Absent),
            column("generated", "INTEGER", SchemaDefaultKind::Absent),
            column("other", "VARCHAR(32) UNSIGNED", SchemaDefaultKind::Absent),
            column("key", "INTEGER", SchemaDefaultKind::Absent),
        ]);
        baseline.columns[1]
            .properties
            .insert("design_locked".to_owned(), "true".to_owned());
        baseline.columns[1]
            .properties
            .insert("generation_expression".to_owned(), "source + 1".to_owned());
        baseline.columns[1].properties.insert(
            "arbitrary_native_attribute".to_owned(),
            "retained".to_owned(),
        );
        baseline.columns[3]
            .properties
            .insert("identity_alias".to_owned(), "true".to_owned());
        baseline.primary_key.push("key".to_owned());
        let mut draft = Draft::from_snapshot(baseline.clone(), None);
        assert!(!draft.fields()[0].locked);
        assert!(draft.fields()[1].locked);
        assert!(draft.fields()[2].locked);
        assert_eq!(draft.fields()[2].declared_type, "VARCHAR(32) UNSIGNED");
        assert!(!draft.can_edit(2, Property::Type));
        assert!(!draft.can_edit(4, Property::Nullable));
        assert!(!draft.can_edit(1, Property::PrimaryKey));
        assert_eq!(draft.remove(4), Err(DraftError::ReadOnly));
        assert_eq!(draft.remove(2), Err(DraftError::ReadOnly));
        assert_eq!(draft.move_field(1, 1), Err(DraftError::ReadOnly));
        assert!(!draft.dirty());
        assert_eq!(
            draft.edit(1, FieldEdit::Name("renamed".to_owned())),
            Err(DraftError::OpaqueDependency)
        );
        assert_eq!(
            draft.native_attributes(2).unwrap(),
            [
                ("arbitrary_native_attribute", "retained"),
                ("generation_expression", "source + 1"),
            ],
        );
        assert_eq!(draft.original_snapshot, Some(baseline));
    }

    #[test]
    fn orders_primary_key_independently_of_grid_and_undoes_stable_id_edits() {
        let mut draft = Draft::new("draft".to_owned(), Some(capabilities()));
        let first = draft.add().unwrap();
        let second = draft.add().unwrap();
        assert!(draft.edit(first, FieldEdit::PrimaryKey(Some(1))).unwrap());
        assert!(draft.edit(second, FieldEdit::PrimaryKey(Some(1))).unwrap());
        assert!(draft.move_field(second, -1).unwrap());
        assert_eq!(
            draft
                .fields()
                .iter()
                .map(|field| (field.id, field.primary_key))
                .collect::<Vec<_>>(),
            [(second, Some(1)), (first, Some(2))]
        );
        assert_eq!(draft.remove(second), Err(DraftError::Dependency));
        assert!(draft.edit(second, FieldEdit::PrimaryKey(None)).unwrap());
        assert!(draft.remove(second).unwrap());
        assert_eq!(draft.fields()[0].primary_key, Some(1));
        assert!(draft.undo());
        assert_eq!(draft.fields()[0].id, second);
        assert!(draft.undo());
        assert_eq!(draft.fields()[1].primary_key, Some(2));
        let third = draft.add().unwrap();
        assert!(draft.undo());
        assert!(draft.add().unwrap() > third);
        assert_eq!(
            draft.edit(third, FieldEdit::Name("gone".to_owned())),
            Err(DraftError::Stale)
        );
    }

    #[test]
    fn incomplete_snapshot_or_unavailable_capability_is_read_only() {
        let mut baseline = snapshot(vec![column("name", "INTEGER", SchemaDefaultKind::Absent)]);
        baseline.field_capabilities = None;
        let mut draft = Draft::from_snapshot(baseline, None);
        assert_eq!(draft.fields()[0].name, "name");
        assert!(draft.read_only());
        assert_eq!(draft.add(), Err(DraftError::ReadOnly));
        assert!(!draft.can_undo());
        assert!(!draft.dirty());
    }

    #[test]
    fn undo_is_scoped_and_drops_only_the_oldest_workspace_entries() {
        let mut draft = Draft::new("start".to_owned(), Some(capabilities()));
        let mut other = Draft::new("other".to_owned(), Some(capabilities()));
        other.rename_table("changed".to_owned()).unwrap();
        for index in 0..=MAX_UNDO_STEPS {
            assert!(draft.rename_table(format!("table_{index}")).unwrap());
        }
        for _ in 0..MAX_UNDO_STEPS {
            assert!(draft.undo());
        }
        assert_eq!(draft.name(), "table_0");
        assert!(!draft.undo());
        assert_eq!(other.name(), "changed");
        assert!(other.undo());
        assert!(!other.dirty());
    }
}
