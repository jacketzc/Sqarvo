//! Ordered index keys in a local table draft and their native GTK editor.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::{gio, glib, prelude::*};

use super::chrome::{ActionBar, ActionButton, DesignSplit};
use super::draft::{Draft, DraftError, Field, FieldId, NAME_MAX_CHARS, validate_name};
use super::properties::{property_label, property_value};
use crate::layout::{self, Metrics};
use crate::proto::services::v1::{ReadSnapshotResponse, SchemaIndex, SchemaIndexPart, SchemaType};
use crate::{grid_style, icons, l10n};

const MAX_INDEXES: usize = 512;
// Bound the index editor to the service's supported width for simple keys.
const MAX_KEY_PARTS: usize = 16;
const COLLATIONS: [&str; 3] = ["BINARY", "NOCASE", "RTRIM"];
const EDIT: &str = "index.edit";
const DESCENDING: &str = "index.descending";
const COLLATION: &str = "index.collation";
const PREFIX_REQUIRED: &str = "index.prefix_for_large_values";
const SHARED_UNIQUE_NAMES: &str = "constraint.unique_names_share_indexes";

type IndexId = u64;
static NEXT_INDEX: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Ascending,
    Descending,
}

impl Direction {
    fn from_snapshot(part: &SchemaIndexPart) -> Option<Self> {
        match (
            property(&part.properties, "descending"),
            property(&part.properties, "order"),
        ) {
            (Some("false"), None) | (None, Some("A")) => Some(Self::Ascending),
            (Some("true"), None) | (None, Some("D")) => Some(Self::Descending),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Ascending => "table_design.index_ascending",
            Self::Descending => "table_design.index_descending",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexOrigin {
    Standalone,
    PrimaryKey,
    UniqueConstraint,
    Unknown,
}

impl IndexOrigin {
    fn from_snapshot(index: &SchemaIndex, snapshot: &ReadSnapshotResponse) -> Self {
        match property(&index.properties, "sqlite.origin") {
            Some("pk") => Self::PrimaryKey,
            Some("u") => Self::UniqueConstraint,
            Some("c") => Self::Standalone,
            Some(_) => Self::Unknown,
            None if index.properties.contains_key("index_type") => {
                if index.name == "PRIMARY" {
                    Self::PrimaryKey
                } else if snapshot.constraints.iter().any(|constraint| {
                    constraint.kind == "UNIQUE"
                        && constraint.name.as_deref() == Some(index.name.as_str())
                }) {
                    Self::UniqueConstraint
                } else {
                    Self::Standalone
                }
            }
            None => Self::Unknown,
        }
    }

    fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Standalone => "table_design.index_standalone",
            Self::PrimaryKey => "table_design.index_backing_primary",
            Self::UniqueConstraint => "table_design.index_backing_unique",
            Self::Unknown => "table_design.unknown",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    field: Option<FieldId>,
    direction: Option<Direction>,
    collation: Option<String>,
    source_position: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
struct Index {
    id: IndexId,
    name: String,
    unique: Option<bool>,
    origin: IndexOrigin,
    parts: Vec<Part>,
    source: Option<Arc<SchemaIndex>>,
    protected: bool,
    opaque: bool,
}

impl Index {
    fn from_snapshot(
        index: &SchemaIndex,
        snapshot: &ReadSnapshotResponse,
        resolve_field: &dyn Fn(&str) -> Option<FieldId>,
    ) -> Self {
        let origin = IndexOrigin::from_snapshot(index, snapshot);
        let parts: Vec<_> = index
            .parts
            .iter()
            .enumerate()
            .filter(|(_, part)| property(&part.properties, "sqlite.key") != Some("false"))
            .map(|(pos, part)| Part {
                field: part.column.as_deref().and_then(resolve_field),
                direction: Direction::from_snapshot(part),
                collation: part.properties.get("collation").cloned(),
                source_position: Some(pos),
            })
            .collect();
        let partial =
            property(&index.properties, "sqlite.partial").is_some_and(|value| value != "false");
        let opaque = partial
            || origin == IndexOrigin::Unknown
            || parts.is_empty()
            || parts.iter().any(|part| part.field.is_none())
            || index.properties.contains_key("sqlite.origin")
                && property(&index.properties, "sqlite.partial").is_none();
        let supported_index = if index.properties.contains_key("sqlite.origin") {
            property(&index.properties, "sqlite.partial") == Some("false")
                && index.native_definition.is_some()
                && index
                    .properties
                    .keys()
                    .all(|key| matches!(key.as_str(), "sqlite.origin" | "sqlite.partial"))
        } else {
            property(&index.properties, "index_type") == Some("BTREE")
                && property(&index.properties, "ignored") == Some("NO")
                && index
                    .properties
                    .iter()
                    .all(|(key, value)| match key.as_str() {
                        "index_type" | "ignored" => true,
                        "engine_comment" | "comment" => value.is_empty(),
                        _ => false,
                    })
        };
        let supported_parts = parts.iter().all(|part| {
            let source = part.source_position.and_then(|pos| index.parts.get(pos));
            part.direction.is_some()
                && part.collation.as_deref().is_none_or(known_collation)
                && source.is_some_and(|source| {
                    source
                        .properties
                        .iter()
                        .all(|(key, value)| match key.as_str() {
                            "order" | "descending" | "collation" => true,
                            "sqlite.part_kind" => value == "column",
                            "sqlite.key" => value == "true",
                            _ => false,
                        })
                })
        });
        let protected = origin != IndexOrigin::Standalone
            || opaque
            || index.unique.is_none()
            || !supported_index
            || !supported_parts
            || parts.len() > MAX_KEY_PARTS
            || backs_foreign_key(index, snapshot);
        Self {
            id: NEXT_INDEX.fetch_add(1, Ordering::Relaxed),
            name: index.name.clone(),
            unique: index.unique,
            origin,
            parts,
            source: Some(Arc::new(index.clone())),
            protected,
            opaque,
        }
    }

    fn available_for_edit(&self, draft: &Draft) -> bool {
        !(self.protected
            || (draft.mysql_snapshot()
                && self.source.is_some()
                && !draft.mysql_action_available("drop_index")))
            && self.parts.iter().all(|part| {
                part.field
                    .and_then(|id| draft.field(id))
                    .is_some_and(|field| eligible_field(field, draft))
                    && (part.direction != Some(Direction::Descending)
                        || draft.structure_capability(DESCENDING))
                    && (part.collation.is_none() || draft.structure_capability(COLLATION))
            })
    }

    fn part_name(&self, part: &Part, draft: &Draft) -> String {
        if let Some(field) = part.field.and_then(|id| draft.field(id)) {
            return field.name.clone();
        }
        let Some(source) = self.source_part(part) else {
            return l10n::t("table_design.unknown").to_owned();
        };
        if let Some(name) = &source.column {
            name.clone()
        } else if let Some(expression) = source.properties.get("expression") {
            expression.clone()
        } else if property(&source.properties, "sqlite.part_kind") == Some("rowid") {
            "rowid".to_owned()
        } else {
            l10n::t("table_design.index_native_part").to_owned()
        }
    }

    fn source_part(&self, part: &Part) -> Option<&SchemaIndexPart> {
        self.source.as_ref()?.parts.get(part.source_position?)
    }

    fn same_design(&self, input: &IndexInput) -> bool {
        self.name == input.name
            && self.unique == Some(input.unique)
            && self.parts.len() == input.parts.len()
            && self.parts.iter().zip(&input.parts).all(|(part, input)| {
                part.field == Some(input.field)
                    && part.direction == Some(input.direction)
                    && part.collation == input.collation
            })
    }
}

/// Identify an index that could support a known foreign key. The database
/// owns the final choice of supporting index.
fn backs_foreign_key(index: &SchemaIndex, snapshot: &ReadSnapshotResponse) -> bool {
    let sqlite = index.properties.contains_key("sqlite.origin");
    let unique = index.unique == Some(true);
    if sqlite
        && unique
        && snapshot
            .dependencies
            .iter()
            .any(|dependency| dependency.kind == "referencing_table")
    {
        // The inbound relation is known, but its selected key is not.
        return true;
    }
    let columns: Vec<_> = index
        .parts
        .iter()
        .filter(|part| property(&part.properties, "sqlite.key") != Some("false"))
        .map(|part| part.column.as_deref())
        .collect();
    snapshot.constraints.iter().any(|constraint| {
        if !matches!(constraint.kind.as_str(), "FOREIGN KEY" | "foreign_key") {
            return false;
        }
        let matches_prefix = |key: &[Option<&str>]| {
            !key.is_empty()
                && key.len() <= columns.len()
                && key.iter().zip(&columns).all(|(lhs, rhs)| {
                    lhs.zip(*rhs)
                        .is_some_and(|(lhs, rhs)| lhs.eq_ignore_ascii_case(rhs))
                })
        };
        if !sqlite
            && matches_prefix(
                &constraint
                    .columns
                    .iter()
                    .map(|name| Some(name.as_str()))
                    .collect::<Vec<_>>(),
            )
        {
            return true;
        }
        let self_reference = snapshot.target.as_ref().is_some_and(|target| {
            property(&constraint.properties, "referenced_table")
                .is_some_and(|table| table.eq_ignore_ascii_case(&target.name))
                && property(&constraint.properties, "referenced_catalog")
                    .is_some_and(|catalog| catalog.eq_ignore_ascii_case(&target.catalog))
        });
        self_reference
            && (!sqlite || unique)
            && matches_prefix(
                &constraint
                    .referenced_columns
                    .iter()
                    .map(|column| column.name.as_deref())
                    .collect::<Vec<_>>(),
            )
    })
}

fn property<'a>(properties: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    properties.get(key).map(String::as_str)
}

fn known_collation(value: &str) -> bool {
    COLLATIONS
        .iter()
        .any(|name| value.eq_ignore_ascii_case(name))
}

fn eligible_field(field: &Field, draft: &Draft) -> bool {
    // The native column definitions stay locked. A supported named column
    // can still be referenced by a new standalone index.
    (!field.locked || draft.mysql_index_can_reference(field))
        && !(draft.structure_capability(PREFIX_REQUIRED)
            && field.type_kind.is_some_and(|kind| {
                matches!(
                    SchemaType::try_from(kind),
                    Ok(SchemaType::Text | SchemaType::Blob)
                )
            }))
}

fn user_can_edit(draft: &Draft) -> bool {
    let writable = if draft.mysql_snapshot() {
        draft.mysql_action_available("create_index")
    } else {
        !draft.read_only()
    };
    writable && draft.coverage_available("indexes") && draft.structure_capability(EDIT)
}

/// The index projection lives in the same state and Undo history as fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Indexes(Vec<Index>);

#[derive(Clone, PartialEq, Eq)]
struct PartInput {
    field: FieldId,
    direction: Direction,
    collation: Option<String>,
}

pub(super) struct IndexInput {
    name: String,
    unique: bool,
    parts: Vec<PartInput>,
}

pub(super) enum IndexEdit {
    Add(IndexInput),
    Replace(IndexId, IndexInput),
    Remove(IndexId),
}

impl Indexes {
    pub(super) fn plan_changes(
        &self,
        draft: &Draft,
        original: &Self,
    ) -> Result<Vec<crate::proto::services::v1::schema_draft_step::Action>, DraftError> {
        use crate::proto::services::v1::{SchemaCreateIndex, schema_draft_step::Action};
        let mut actions = Vec::new();
        for old in &original.0 {
            if self.0.iter().all(|index| index != old) {
                if !old.available_for_edit(draft) {
                    return Err(DraftError::ReadOnly);
                }
                actions.push(Action::DropIndex(old.name.clone()));
            }
        }
        for index in &self.0 {
            if original.0.iter().any(|old| old == index) {
                continue;
            }
            let columns = index
                .parts
                .iter()
                .map(|part| {
                    if part.direction != Some(Direction::Ascending) || part.collation.is_some() {
                        return Err(DraftError::Invalid);
                    }
                    part.field
                        .and_then(|id| draft.field(id))
                        .map(|field| field.name.clone())
                        .ok_or(DraftError::Invalid)
                })
                .collect::<Result<_, _>>()?;
            actions.push(Action::CreateIndex(SchemaCreateIndex {
                name: index.name.clone(),
                columns,
                unique: index.unique.ok_or(DraftError::Invalid)?,
            }));
        }
        Ok(actions)
    }

    pub(super) fn from_snapshot(
        snapshot: &ReadSnapshotResponse,
        resolve_field: &dyn Fn(&str) -> Option<FieldId>,
    ) -> Self {
        Self(
            snapshot
                .indexes
                .iter()
                .map(|index| Index::from_snapshot(index, snapshot, resolve_field))
                .collect(),
        )
    }

    pub(super) fn dependency(&self, field: FieldId) -> Option<&str> {
        self.0
            .iter()
            .find(|index| {
                index.origin != IndexOrigin::PrimaryKey
                    && index.parts.iter().any(|part| part.field == Some(field))
            })
            .map(|index| index.name.as_str())
    }

    pub(super) fn name_in_use(&self, name: &str) -> bool {
        self.0
            .iter()
            .any(|index| index.name.eq_ignore_ascii_case(name))
    }

    pub(super) fn opaque(&self) -> bool {
        self.0.iter().any(|index| index.opaque)
    }

    pub(super) fn bytes(&self, capacity: bool) -> usize {
        let string = |s: &String| if capacity { s.capacity() } else { s.len() };
        let props = |m: &HashMap<String, String>| {
            m.iter()
                .map(|(key, value)| string(key) + string(value))
                .sum::<usize>()
                + if capacity {
                    m.capacity() * (size_of::<(String, String)>() + 1)
                } else {
                    0
                }
        };
        self.0
            .iter()
            .map(|index| {
                string(&index.name)
                    + index
                        .parts
                        .iter()
                        .filter_map(|part| part.collation.as_ref())
                        .map(string)
                        .sum::<usize>()
                    + index.source.as_ref().map_or(0, |source| {
                        string(&source.name)
                            + source.native_definition.as_ref().map_or(0, string)
                            + props(&source.properties)
                            + source
                                .parts
                                .iter()
                                .map(|part| {
                                    part.column.as_ref().map_or(0, string) + props(&part.properties)
                                })
                                .sum::<usize>()
                            + if capacity {
                                size_of::<SchemaIndex>()
                                    + source.parts.capacity() * size_of::<SchemaIndexPart>()
                            } else {
                                0
                            }
                    })
                    + if capacity {
                        index.parts.capacity() * size_of::<Part>()
                    } else {
                        0
                    }
            })
            .sum::<usize>()
            + if capacity {
                self.0.capacity() * size_of::<Index>()
            } else {
                0
            }
    }

    pub(super) fn edit(&mut self, edit: IndexEdit, draft: &Draft) -> Result<(), DraftError> {
        if !user_can_edit(draft) {
            return Err(DraftError::ReadOnly);
        }
        let (position, input) = match edit {
            IndexEdit::Add(input) => {
                if self.0.len() >= MAX_INDEXES {
                    return Err(DraftError::Limit);
                }
                (None, input)
            }
            IndexEdit::Replace(id, input) => (Some(self.editable_position(id, draft)?), input),
            IndexEdit::Remove(id) => {
                let position = self.editable_position(id, draft)?;
                self.0.remove(position);
                return Ok(());
            }
        };
        self.validate(&input, position, draft)?;
        if let Some(position) = position {
            let index = &mut self.0[position];
            if !index.same_design(&input) {
                index.parts = build_parts(input.parts, &index.parts);
                index.name = input.name;
                index.unique = Some(input.unique);
            }
        } else {
            self.0.push(Index {
                id: NEXT_INDEX.fetch_add(1, Ordering::Relaxed),
                name: input.name,
                unique: Some(input.unique),
                origin: IndexOrigin::Standalone,
                parts: build_parts(input.parts, &[]),
                source: None,
                protected: false,
                opaque: false,
            });
        }
        Ok(())
    }

    fn editable_position(&self, id: IndexId, draft: &Draft) -> Result<usize, DraftError> {
        let position = self
            .0
            .iter()
            .position(|index| index.id == id)
            .ok_or(DraftError::Stale)?;
        if self.0[position].available_for_edit(draft) {
            Ok(position)
        } else {
            Err(DraftError::ReadOnly)
        }
    }

    fn validate(
        &self,
        input: &IndexInput,
        position: Option<usize>,
        draft: &Draft,
    ) -> Result<(), DraftError> {
        validate_name(&input.name)?;
        if input.parts.is_empty() || input.parts.len() > MAX_KEY_PARTS {
            return Err(DraftError::Invalid);
        }
        if (draft.structure_capability(SHARED_UNIQUE_NAMES)
            && (input.name.eq_ignore_ascii_case("PRIMARY")
                || draft.constraints().unique_name_in_use(&input.name)))
            || self.0.iter().enumerate().any(|(i, index)| {
                Some(i) != position && index.name.eq_ignore_ascii_case(&input.name)
            })
        {
            return Err(DraftError::Duplicate);
        }
        let mut seen = HashSet::new();
        for part in &input.parts {
            let field = draft.field(part.field).ok_or(DraftError::Stale)?;
            if !seen.insert(part.field) {
                return Err(DraftError::Invalid);
            }
            if !eligible_field(field, draft)
                || part.direction == Direction::Descending
                    && !draft.structure_capability(DESCENDING)
                || part.collation.as_deref().is_some_and(|name| {
                    !draft.structure_capability(COLLATION) || !known_collation(name)
                })
            {
                return Err(DraftError::ReadOnly);
            }
        }
        Ok(())
    }
}

fn build_parts(input: Vec<PartInput>, previous: &[Part]) -> Vec<Part> {
    input
        .into_iter()
        .map(|part| Part {
            field: Some(part.field),
            direction: Some(part.direction),
            collation: part.collation,
            source_position: previous
                .iter()
                .find(|old| old.field == Some(part.field))
                .and_then(|old| old.source_position),
        })
        .collect()
}

const COLUMN_LABELS: [&str; 4] = [
    "table_design.field_name",
    "table_design.index_ordered_fields",
    "table_design.index_unique",
    "table_design.index_origin",
];

#[derive(Clone, PartialEq, Eq)]
struct GridRow {
    id: IndexId,
    cells: [String; COLUMN_LABELS.len()],
    details: String,
    parts: Vec<[String; 2]>,
    input: Option<(String, bool, Vec<PartInput>)>,
}

impl GridRow {
    fn project(index: &Index, draft: &Draft) -> Option<Self> {
        let key_parts = if index.origin == IndexOrigin::PrimaryKey {
            let mut key: Vec<_> = draft
                .fields()
                .iter()
                .filter_map(|field| field.primary_key.map(|rank| (rank, field.id)))
                .collect();
            key.sort_unstable();
            if key.is_empty() {
                return None;
            }
            key.into_iter()
                .map(|(_, id)| {
                    index
                        .parts
                        .iter()
                        .find(|part| part.field == Some(id))
                        .cloned()
                        .unwrap_or(Part {
                            field: Some(id),
                            direction: None,
                            collation: None,
                            source_position: None,
                        })
                })
                .collect()
        } else {
            index.parts.clone()
        };
        let parts = key_parts
            .iter()
            .map(|part| {
                format!(
                    "{} {}",
                    index.part_name(part, draft),
                    part.direction
                        .map_or_else(|| l10n::t("table_design.unknown"), Direction::label)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let unique = l10n::t(match index.unique {
            None => "table_design.unknown",
            Some(true) => "table_design.yes",
            Some(false) => "table_design.no",
        });
        let input = if index.available_for_edit(draft) {
            Some((
                index.name.clone(),
                index.unique?,
                index
                    .parts
                    .iter()
                    .map(|part| {
                        Some(PartInput {
                            field: part.field?,
                            direction: part.direction?,
                            collation: part.collation.clone(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
            ))
        } else {
            None
        };
        Some(Self {
            id: index.id,
            cells: [
                index.name.clone(),
                parts,
                unique.to_owned(),
                index.origin.label().to_owned(),
            ],
            details: index_details(index, &key_parts, draft),
            parts: key_parts
                .iter()
                .map(|part| {
                    [
                        index.part_name(part, draft),
                        part.direction
                            .map_or_else(|| l10n::t("table_design.unknown"), Direction::label)
                            .to_owned(),
                    ]
                })
                .collect(),
            input,
        })
    }
}

fn index_details(index: &Index, parts: &[Part], draft: &Draft) -> String {
    fn describe(properties: &HashMap<String, String>, skip: &[&str]) -> Vec<String> {
        let mut props: Vec<_> = properties
            .iter()
            .filter(|(key, value)| !skip.contains(&key.as_str()) && !value.is_empty())
            .collect();
        props.sort_unstable_by(|a, b| a.0.cmp(b.0));
        props
            .into_iter()
            .map(|(key, value)| format!("{key} = {value}"))
            .collect()
    }
    let mut lines = Vec::new();
    if let Some(source) = &index.source {
        lines.extend(describe(
            &source.properties,
            &["sqlite.origin", "expression", "predicate"],
        ));
        if let Some(predicate) = source.properties.get("predicate") {
            lines.push(l10n::tf(
                "table_design.index_predicate",
                &[("expression", predicate.clone())],
            ));
        }
    }
    for part in parts {
        let mut properties = index.source_part(part).map_or_else(Vec::new, |source| {
            describe(
                &source.properties,
                &[
                    "sqlite.key",
                    "sqlite.part_kind",
                    "descending",
                    "order",
                    "collation",
                    "expression",
                ],
            )
        });
        if let Some(collation) = &part.collation {
            properties.push(format!(
                "{} = {collation}",
                l10n::t("table_design.field_collation")
            ));
        }
        if !properties.is_empty() {
            let name = index.part_name(part, draft);
            lines.push(format!("{name}  ·  {}", properties.join(", ")));
        }
    }
    if let Some(raw) = index
        .source
        .as_ref()
        .and_then(|source| source.native_definition.as_ref())
    {
        lines.push(l10n::t("table_design.index_original").to_owned());
        lines.push(raw.clone());
    }
    if lines.is_empty() {
        l10n::t("table_design.index_no_extra").to_owned()
    } else {
        lines.join("\n")
    }
}

#[derive(Clone, Default)]
struct EditorContext {
    fields: Vec<(FieldId, String)>,
    can_descend: bool,
    can_collate: bool,
}

type ApplyIndex = dyn Fn(IndexEdit) -> Result<bool, DraftError>;

struct ToolbarButton {
    button: gtk::Button,
    icon: gtk::Image,
    label: &'static str,
}

impl ToolbarButton {
    fn new(key: &'static str, icon_name: &str) -> Self {
        let label = l10n::t(key);
        let icon = gtk::Image::from_icon_name(icon_name);
        let button = gtk::Button::builder()
            .child(&icon)
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("query-control");
        button.add_css_class("objects-action-icon");
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        Self {
            label,
            button,
            icon,
        }
    }

    fn update(&self, visible: bool, unavailable: Option<&str>) {
        self.button.set_visible(visible);
        self.button.set_sensitive(unavailable.is_none());
        self.button
            .set_tooltip_text(Some(unavailable.unwrap_or(self.label)));
        self.button
            .update_property(&[gtk::accessible::Property::Description(
                unavailable.unwrap_or_default(),
            )]);
    }
}

struct IndexUi {
    root: gtk::Box,
    model: gio::ListStore,
    selection: gtk::SingleSelection,
    grid: gtk::ColumnView,
    columns: Vec<gtk::ColumnViewColumn>,
    user_widths: Cell<[Option<(i32, layout::Tier)>; COLUMN_LABELS.len()]>,
    sizing: Cell<bool>,
    toolbar: ActionBar,
    split: DesignSplit,
    details: gtk::Box,
    detail_status: gtk::Label,
    detail_projection: RefCell<Option<GridRow>>,
    empty: gtk::Label,
    add: ActionButton,
    edit: ActionButton,
    remove: ActionButton,
    allowed: Cell<bool>,
    frozen: Cell<bool>,
    context: RefCell<EditorContext>,
    editor: RefCell<Option<Rc<IndexEditor>>>,
    apply: Box<ApplyIndex>,
}

pub(super) struct IndexPage(Rc<IndexUi>);

impl IndexPage {
    pub(super) fn new(apply: impl Fn(IndexEdit) -> Result<bool, DraftError> + 'static) -> Self {
        let root = named_group(l10n::t("table_design.indexes"), gtk::Orientation::Vertical);
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(model.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        let grid = grid_style::view(selection.clone());
        grid.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "table_design.index_grid",
        ))]);
        let columns: Vec<_> = COLUMN_LABELS
            .iter()
            .enumerate()
            .map(|(position, key)| {
                let column =
                    gtk::ColumnViewColumn::new(Some(l10n::t(key)), Some(label_factory(position)));
                column.set_resizable(true);
                column.set_expand(position < 2);
                grid.append_column(&column);
                column
            })
            .collect();
        grid.append_column(&grid_style::resize_sentinel());
        let frame = grid_style::frame(&grid_style::viewport(&grid));
        frame.set_vexpand(true);
        let empty = paragraph("");
        empty.set_halign(gtk::Align::Center);
        empty.set_valign(gtk::Align::Center);
        empty.set_can_target(false);
        empty.add_css_class("dim-label");
        frame.add_overlay(&empty);
        let upper = gtk::Box::new(gtk::Orientation::Vertical, 0);
        upper.append(&frame);
        let toolbar = ActionBar::new(l10n::t("table_design.index_actions"));
        let add = ActionButton::new(icons::ADD_ROW, l10n::t("table_design.index_add"));
        let edit = ActionButton::new("document-edit-symbolic", l10n::t("table_design.index_edit"));
        let remove = ActionButton::new(icons::DELETE_ROWS, l10n::t("table_design.index_remove"));
        for action in [&add, &edit, &remove] {
            toolbar.append(action.widget());
        }
        upper.append(toolbar.widget());

        let details = named_group(
            l10n::t("table_design.index_details"),
            gtk::Orientation::Vertical,
        );
        let detail_status = property_label(l10n::t("table_design.index_select"));
        detail_status.add_css_class("design-property-note");
        details.append(&detail_status);
        let details_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&details)
            .build();
        let split = DesignSplit::new(&upper, &details_scroll, l10n::t("table_design.indexes"));
        root.append(split.widget());
        let ui = Rc::new(IndexUi {
            root,
            model,
            selection,
            grid,
            columns,
            user_widths: Cell::new([None; COLUMN_LABELS.len()]),
            sizing: Cell::new(false),
            toolbar,
            split,
            details,
            detail_status,
            detail_projection: RefCell::new(None),
            empty,
            add,
            edit,
            remove,
            allowed: Cell::new(false),
            frozen: Cell::new(false),
            context: RefCell::new(EditorContext::default()),
            editor: RefCell::new(None),
            apply: Box::new(apply),
        });
        ui.connect();
        Self(ui)
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    pub(super) fn apply_metrics(&self, metrics: &Metrics) {
        let ui = &self.0;
        ui.toolbar.apply_metrics(metrics);
        ui.split.apply_metrics(metrics);
        ui.details.set_margin_start(metrics.design_property_padding);
        ui.details.set_margin_end(metrics.design_property_padding);
        ui.details.set_margin_top(metrics.design_property_padding);
        ui.details
            .set_margin_bottom(metrics.design_property_padding);
        ui.details.set_spacing(metrics.design_property_row_gap);
        for action in [&ui.add, &ui.edit, &ui.remove] {
            action.apply_metrics(metrics);
        }
        ui.size_columns(metrics);
        ui.render_detail();
    }

    pub(super) fn dismiss_editor(&self) {
        self.0.dismiss_editor();
    }

    pub(super) fn render(&self, draft: &Draft, frozen: bool) {
        let ui = &self.0;
        ui.dismiss_editor();
        let available = draft.coverage_available("indexes");
        ui.allowed.set(draft.structure_capability(EDIT));
        ui.frozen.set(frozen || !user_can_edit(draft));
        ui.context.replace(EditorContext {
            fields: draft
                .fields()
                .iter()
                .filter(|field| eligible_field(field, draft))
                .map(|field| (field.id, field.name.clone()))
                .collect(),
            can_descend: draft.structure_capability(DESCENDING)
                && !(draft.mysql_snapshot()
                    && draft.snapshot().is_some_and(|snapshot| snapshot.exists)),
            can_collate: draft.structure_capability(COLLATION),
        });
        let selected = ui.selected().map(|row| row.id);
        let rows: Vec<_> = draft
            .indexes()
            .0
            .iter()
            .filter_map(|index| GridRow::project(index, draft))
            .collect();
        let same = ui.model.n_items() as usize == rows.len()
            && rows.iter().enumerate().all(|(i, row)| {
                ui.model
                    .item(i as u32)
                    .and_downcast::<glib::BoxedAnyObject>()
                    .is_some_and(|item| *item.borrow::<GridRow>() == *row)
            });
        ui.empty.set_visible(rows.is_empty() || !available);
        ui.empty.set_label(l10n::t(if available {
            "table_design.index_empty"
        } else {
            "table_design.index_unknown"
        }));
        if !same {
            let position = selected.and_then(|id| rows.iter().position(|row| row.id == id));
            let rows: Vec<_> = rows.into_iter().map(glib::BoxedAnyObject::new).collect();
            ui.model.splice(0, ui.model.n_items(), &rows);
            ui.selection
                .set_selected(position.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
            ui.size_columns(&layout::metrics());
        }
        ui.update_selection();
    }
}

impl Drop for IndexUi {
    fn drop(&mut self) {
        if let Some(editor) = self.editor.get_mut().take()
            && editor.popover.parent().is_some()
        {
            editor.popover.unparent();
        }
    }
}

impl IndexUi {
    fn connect(self: &Rc<Self>) {
        for (index, column) in self.columns.iter().enumerate() {
            let weak = Rc::downgrade(self);
            column.connect_fixed_width_notify(move |column| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.sizing.get() {
                    return;
                }
                let width = column.fixed_width();
                if width >= 0 {
                    column.set_expand(false);
                    ui.record_width(index, width, "user");
                    return;
                }
                // Native GtkColumnView issues a negative reset for a header double-click.
                let weak = Rc::downgrade(&ui);
                let column = column.downgrade();
                glib::idle_add_local_once(move || {
                    if let (Some(ui), Some(column)) = (weak.upgrade(), column.upgrade())
                        && column.fixed_width() == -1
                    {
                        let width = ui.fit_width(index, &layout::metrics());
                        ui.record_width(index, width, "fit");
                        ui.size_columns(&layout::metrics());
                    }
                });
            });
        }
        self.selection.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.update_selection();
                }
            }
        });
        for (anchor, existing) in [(self.add.widget(), false), (self.edit.widget(), true)] {
            let weak = Rc::downgrade(self);
            anchor.connect_clicked(move |button| {
                if let Some(ui) = weak.upgrade() {
                    ui.open_editor(button, existing);
                }
            });
        }
        self.remove.widget().connect_clicked({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(ui) = weak.upgrade()
                    && let Some(row) = ui.selected().filter(|row| row.input.is_some())
                    && !ui.frozen.get()
                    && let Err(error) = (ui.apply)(IndexEdit::Remove(row.id))
                {
                    ui.detail_status.set_label(error.message());
                    ui.detail_status.set_visible(true);
                }
            }
        });
    }

    fn fit_width(&self, index: usize, metrics: &Metrics) -> i32 {
        let measure = grid_style::ColumnMeasure::new(&self.grid, *metrics);
        let title = l10n::t(COLUMN_LABELS[index]);
        let mut widest = measure.header(title);
        for position in 0..self.model.n_items() {
            if widest >= measure.limit() {
                break;
            }
            if let Some(item) = self
                .model
                .item(position)
                .and_downcast::<glib::BoxedAnyObject>()
            {
                widest = widest.max(measure.plain(&item.borrow::<GridRow>().cells[index]));
            }
        }
        let minimum = match index {
            0 => metrics.design_grid_name_min,
            1 => metrics.design_grid_parts_min,
            3 => metrics.design_grid_kind_min,
            _ => metrics.table_grid_column_min,
        };
        measure.fit(widest).max(minimum)
    }

    fn size_columns(&self, metrics: &Metrics) {
        let current_tier = layout::current_tier();
        self.sizing.set(true);
        for (index, column) in self.columns.iter().enumerate() {
            let preferred = self.user_widths.get()[index];
            let width = preferred.map_or_else(
                || self.fit_width(index, metrics),
                |width| grid_style::manual_width_for_tier(width, current_tier),
            );
            column.set_expand(index < 2 && preferred.is_none());
            column.set_fixed_width(width);
        }
        self.sizing.set(false);
    }

    fn record_width(&self, index: usize, width: i32, action: &str) {
        let mut widths = self.user_widths.get();
        widths[index] = Some((width, layout::current_tier()));
        self.user_widths.set(widths);
        if crate::qa::enabled() {
            eprintln!(
                "[design.index-width] {action} {}",
                l10n::t(COLUMN_LABELS[index])
            );
        }
    }

    fn render_detail(&self) {
        while let Some(child) = self.detail_status.next_sibling() {
            self.details.remove(&child);
        }
        let projection = self.detail_projection.borrow();
        let Some(row) = projection.as_ref() else {
            self.detail_status
                .set_label(l10n::t("table_design.index_select"));
            self.detail_status.set_visible(true);
            return;
        };
        self.detail_status.set_visible(false);
        let metrics = layout::metrics();
        let title = property_value(l10n::t("table_design.index_property_details"));
        title.set_selectable(false);
        title.add_css_class("heading");
        self.details.append(&title);
        let properties = gtk::Grid::builder()
            .row_spacing(metrics.design_property_row_gap)
            .column_spacing(metrics.design_property_col_gap)
            .build();
        for (line, column) in [0, 2, 3].into_iter().enumerate() {
            let title = property_label(l10n::t(COLUMN_LABELS[column]));
            title.set_width_request(metrics.design_property_label_width);
            properties.attach(&title, 0, line as i32, 1, 1);
            properties.attach(&property_value(&row.cells[column]), 1, line as i32, 1, 1);
        }
        self.details.append(&properties);

        let parts_label = l10n::t("table_design.index_parts_details");
        let parts = named_group(parts_label, gtk::Orientation::Vertical);
        let heading = property_label(parts_label);
        heading.add_css_class("heading");
        parts.append(&heading);
        let list = gtk::Grid::builder()
            .row_spacing(metrics.design_property_row_gap)
            .column_spacing(metrics.design_property_col_gap)
            .build();
        list.attach(
            &property_label(l10n::t("table_design.index_field")),
            1,
            0,
            1,
            1,
        );
        list.attach(
            &property_label(l10n::t("table_design.index_direction")),
            2,
            0,
            1,
            1,
        );
        for (position, [name, direction]) in row.parts.iter().enumerate() {
            let line = (position + 1) as i32;
            list.attach(&property_label(&line.to_string()), 0, line, 1, 1);
            let field = property_value(name);
            field.set_hexpand(true);
            list.attach(&field, 1, line, 1, 1);
            list.attach(&property_value(direction), 2, line, 1, 1);
        }
        parts.append(&list);
        self.details.append(&parts);
        self.details.append(&property_value(&row.details));
    }

    fn selected(&self) -> Option<GridRow> {
        self.selection
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|item| item.borrow::<GridRow>().clone())
    }

    fn update_selection(&self) {
        let selected = self.selected();
        let disabled = self
            .frozen
            .get()
            .then(|| l10n::t("table_design.error_read_only"));
        let selection_reason = disabled.or_else(|| match &selected {
            None => Some(l10n::t("table_design.index_select")),
            Some(row) if row.input.is_none() => Some(l10n::t("table_design.index_protected")),
            Some(_) => None,
        });
        let add_reason = disabled.or_else(|| {
            if self.context.borrow().fields.is_empty() {
                Some(l10n::t("table_design.index_no_fields"))
            } else if self.model.n_items() as usize >= MAX_INDEXES {
                Some(l10n::t("table_design.error_limit"))
            } else {
                None
            }
        });
        let allowed = self.allowed.get();
        for (action, reason) in [
            (&self.add, add_reason),
            (&self.edit, selection_reason),
            (&self.remove, selection_reason),
        ] {
            action.widget().set_visible(allowed);
            action.set_reason(reason);
        }
        if *self.detail_projection.borrow() != selected {
            self.detail_projection.replace(selected);
            self.render_detail();
        }
    }

    fn open_editor(self: &Rc<Self>, anchor: &gtk::Button, existing: bool) {
        if self.frozen.get() {
            return;
        }
        let (id, input) = if existing {
            let Some(row) = self.selected() else { return };
            let Some((name, unique, parts)) = row.input else {
                return;
            };
            (
                Some(row.id),
                IndexInput {
                    name,
                    unique,
                    parts,
                },
            )
        } else {
            (
                None,
                IndexInput {
                    name: String::new(),
                    unique: false,
                    parts: Vec::new(),
                },
            )
        };
        self.dismiss_editor();
        let editor = IndexEditor::new(id, input, self.context.borrow().clone());
        editor.connect(self);
        editor.popover.set_parent(anchor);
        self.editor.replace(Some(editor.clone()));
        editor.popover.popup();
        editor.name.grab_focus();
    }

    fn dismiss_editor(&self) {
        let editor = self.editor.borrow().clone();
        if let Some(editor) = editor {
            editor.popover.popdown();
        }
    }
}

fn label_factory(position: usize) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let label = grid_style::value_label();
            label.set_width_chars(1);
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(label), Some(row)) = (
            item.child().and_downcast::<gtk::Label>(),
            item.item().and_downcast::<glib::BoxedAnyObject>(),
        ) {
            let row = row.borrow::<GridRow>();
            label.set_label(&row.cells[position]);
            label.set_tooltip_text(Some(&row.cells[position]));
        }
    });
    factory
}

fn named_group(name: &str, orientation: gtk::Orientation) -> gtk::Box {
    let group = gtk::Box::builder()
        .orientation(orientation)
        .accessible_role(gtk::AccessibleRole::Group)
        .build();
    group.update_property(&[gtk::accessible::Property::Label(name)]);
    group
}

fn paragraph(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_width_chars(1);
    label
}

fn editor_button(key: &'static str) -> gtk::Button {
    let button = gtk::Button::with_label(l10n::t(key));
    button.add_css_class("query-control");
    button
}

fn labeled_picker(label: &str, values: &[&str]) -> (gtk::Box, gtk::DropDown) {
    let field = gtk::Box::new(gtk::Orientation::Vertical, layout::metrics().gap_xxs);
    let caption = gtk::Label::new(Some(label));
    caption.set_xalign(0.0);
    let picker = gtk::DropDown::from_strings(values);
    picker.add_css_class("query-control");
    picker.add_css_class("sql-tool-picker");
    picker.update_property(&[gtk::accessible::Property::Label(label)]);
    picker.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        caption.upcast_ref()
    ])]);
    field.append(&caption);
    field.append(&picker);
    (field, picker)
}

struct IndexEditor {
    popover: gtk::Popover,
    id: Option<IndexId>,
    context: EditorContext,
    name: gtk::Entry,
    unique: gtk::CheckButton,
    field_picker: gtk::DropDown,
    field_choices: RefCell<Vec<FieldId>>,
    add: gtk::Button,
    rows: gtk::Box,
    parts: RefCell<Vec<PartInput>>,
    apply: gtk::Button,
    cancel: gtk::Button,
    error: gtk::Label,
}

impl IndexEditor {
    fn new(id: Option<IndexId>, input: IndexInput, context: EditorContext) -> Rc<Self> {
        let metrics = layout::metrics();
        let form = named_group(
            l10n::t("table_design.index_editor"),
            gtk::Orientation::Vertical,
        );
        form.set_spacing(metrics.gap_xs);
        form.add_css_class("table-design-properties");
        let name = gtk::Entry::builder()
            .max_length(NAME_MAX_CHARS)
            .text(&input.name)
            .build();
        let name_label = gtk::Label::new(Some(l10n::t("table_design.index_name")));
        name_label.set_xalign(0.0);
        name.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "table_design.index_name",
        ))]);
        form.append(&name_label);
        form.append(&name);
        let unique = gtk::CheckButton::with_label(l10n::t("table_design.index_unique_checkbox"));
        unique.set_active(input.unique);
        form.append(&unique);
        let menu = gtk::Box::new(gtk::Orientation::Horizontal, metrics.gap_xs);
        let (field_control, field_picker) =
            labeled_picker(l10n::t("table_design.index_field"), &[]);
        field_control.set_hexpand(true);
        field_picker.set_expression(Some(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        )));
        field_picker.set_enable_search(true);
        let add = editor_button("table_design.index_add_field");
        add.set_valign(gtk::Align::End);
        menu.append(&field_control);
        menu.append(&add);
        form.append(&menu);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, metrics.gap_xs);
        let ordered = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height(metrics.table_grid_row_height * 4)
            .child(&rows)
            .build();
        form.append(&ordered);
        let error = paragraph("");
        error.add_css_class("error");
        error.set_visible(false);
        form.append(&error);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, metrics.gap_xs);
        let apply = editor_button("table_design.draft_apply");
        let cancel = editor_button("dialogs.btn_cancel");
        actions.set_halign(gtk::Align::End);
        actions.append(&cancel);
        actions.append(&apply);
        form.append(&actions);
        let popover = gtk::Popover::builder().autohide(true).child(&form).build();
        popover.add_css_class("table-tool-panel");
        let editor = Rc::new(Self {
            popover,
            id,
            context,
            name,
            unique,
            field_picker,
            field_choices: RefCell::new(Vec::new()),
            add,
            rows,
            parts: RefCell::new(input.parts),
            apply,
            cancel,
            error,
        });
        editor.rebuild();
        editor
    }

    fn connect(self: &Rc<Self>, ui: &Rc<IndexUi>) {
        self.popover.connect_closed({
            let ui = Rc::downgrade(ui);
            move |popover| {
                if let Some(ui) = ui.upgrade() {
                    let mut active = ui.editor.borrow_mut();
                    if active
                        .as_ref()
                        .is_some_and(|editor| &editor.popover == popover)
                    {
                        active.take();
                    }
                }
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
        });
        self.cancel.connect_clicked({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.popover.popdown();
                }
            }
        });
        self.add.connect_clicked({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.add_part();
                }
            }
        });
        self.apply.connect_clicked({
            let weak = Rc::downgrade(self);
            let ui = Rc::downgrade(ui);
            move |_| {
                if let (Some(editor), Some(ui)) = (weak.upgrade(), ui.upgrade()) {
                    editor.apply(&ui);
                }
            }
        });
        self.name.connect_changed({
            let weak = Rc::downgrade(self);
            move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.update_apply();
                }
            }
        });
    }

    fn add_part(self: &Rc<Self>) {
        let field = self
            .field_choices
            .borrow()
            .get(self.field_picker.selected() as usize)
            .copied();
        if let Some(field) = field {
            self.parts.borrow_mut().push(PartInput {
                field,
                direction: Direction::Ascending,
                collation: None,
            });
            self.rebuild();
        }
    }

    fn apply(&self, ui: &IndexUi) {
        let is_active = ui
            .editor
            .borrow()
            .as_ref()
            .is_some_and(|editor| editor.popover == self.popover);
        if !is_active || ui.frozen.get() {
            return;
        }
        let input = IndexInput {
            name: self.name.text().to_string(),
            unique: self.unique.is_active(),
            parts: self.parts.borrow().clone(),
        };
        let edit = if let Some(id) = self.id {
            IndexEdit::Replace(id, input)
        } else {
            IndexEdit::Add(input)
        };
        match (ui.apply)(edit) {
            Ok(_) => {
                if self.popover.is_visible() {
                    self.popover.popdown();
                }
            }
            Err(error) => {
                self.error.set_label(if error == DraftError::Duplicate {
                    l10n::t("table_design.index_duplicate")
                } else {
                    error.message()
                });
                self.error.set_visible(true);
            }
        }
    }

    fn update_apply(&self) {
        self.apply
            .set_sensitive(!self.name.text().trim().is_empty() && !self.parts.borrow().is_empty());
    }

    fn rebuild(self: &Rc<Self>) {
        let parts = self.parts.borrow();
        let choices: Vec<_> = self
            .context
            .fields
            .iter()
            .filter(|(id, _)| !parts.iter().any(|part| part.field == *id))
            .collect();
        let names: Vec<_> = choices.iter().map(|(_, name)| name.as_str()).collect();
        self.field_choices
            .replace(choices.iter().map(|(id, _)| *id).collect());
        self.field_picker
            .set_model(Some(&gtk::StringList::new(&names)));
        self.field_picker
            .set_sensitive(!choices.is_empty() && parts.len() < MAX_KEY_PARTS);
        self.add
            .set_sensitive(!choices.is_empty() && parts.len() < MAX_KEY_PARTS);
        while let Some(row) = self.rows.first_child() {
            self.rows.remove(&row);
        }
        for (position, part) in parts.iter().enumerate() {
            self.rows
                .append(&self.part_row(position, part, parts.len()));
        }
        drop(parts);
        self.update_apply();
    }

    fn part_row(self: &Rc<Self>, position: usize, part: &PartInput, count: usize) -> gtk::Box {
        let name = self
            .context
            .fields
            .iter()
            .find(|(id, _)| *id == part.field)
            .map_or_else(|| l10n::t("table_design.unknown"), |(_, name)| name);
        let row = named_group(
            &l10n::tf(
                "table_design.index_field_row",
                &[("field", name.to_owned())],
            ),
            gtk::Orientation::Horizontal,
        );
        row.set_spacing(layout::metrics().gap_xs);
        let label = grid_style::value_label();
        label.set_label(name);
        label.set_width_chars(1);
        label.set_hexpand(true);
        label.set_tooltip_text(Some(name));
        row.append(&label);
        if self.context.can_descend {
            let directions = [Direction::Ascending, Direction::Descending];
            let options = directions.map(Direction::label);
            let (control, order) =
                labeled_picker(l10n::t("table_design.index_direction"), &options);
            order.set_selected(u32::from(part.direction == Direction::Descending));
            order.connect_selected_notify({
                let weak = Rc::downgrade(self);
                move |order| {
                    if let Some(editor) = weak.upgrade()
                        && let Some(direction) = directions.get(order.selected() as usize)
                        && let Some(part) = editor.parts.borrow_mut().get_mut(position)
                    {
                        part.direction = *direction;
                    }
                }
            });
            row.append(&control);
        }
        if self.context.can_collate {
            let inherited = l10n::t("table_design.index_collation_inherit");
            let collations = [inherited, COLLATIONS[0], COLLATIONS[1], COLLATIONS[2]];
            let (control, combo) =
                labeled_picker(l10n::t("table_design.field_collation"), &collations);
            let selected = part
                .collation
                .as_ref()
                .and_then(|value| {
                    COLLATIONS
                        .iter()
                        .position(|candidate| value.eq_ignore_ascii_case(candidate))
                })
                .map_or(0, |index| index + 1);
            combo.set_selected(selected as u32);
            combo.connect_selected_notify({
                let weak = Rc::downgrade(self);
                move |combo| {
                    if let Some(editor) = weak.upgrade()
                        && let Some(part) = editor.parts.borrow_mut().get_mut(position)
                    {
                        part.collation = combo
                            .selected()
                            .checked_sub(1)
                            .and_then(|i| COLLATIONS.get(i as usize))
                            .map(|name| (*name).to_owned());
                    }
                }
            });
            row.append(&control);
        }
        for (key, icon, destination) in [
            (
                "table_design.index_move_up",
                "go-up-symbolic",
                position.checked_sub(1),
            ),
            (
                "table_design.index_move_down",
                "go-down-symbolic",
                (position + 1 < count).then_some(position + 1),
            ),
            ("table_design.index_remove_field", icons::DELETE_ROWS, None),
        ] {
            let button = ToolbarButton::new(key, icon);
            button.icon.set_pixel_size(layout::metrics().icon_box);
            let remove = key == "table_design.index_remove_field";
            button.update(
                true,
                (!remove && destination.is_none()).then(|| l10n::t("table_design.edge")),
            );
            let weak = Rc::downgrade(self);
            button.button.connect_clicked(move |_| {
                let Some(editor) = weak.upgrade() else { return };
                {
                    let mut parts = editor.parts.borrow_mut();
                    if remove {
                        parts.remove(position);
                    } else if let Some(destination) = destination {
                        parts.swap(position, destination);
                    }
                }
                editor.rebuild();
            });
            row.append(&button.button);
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::services::v1::{
        SchemaAvailability, SchemaColumn, SchemaConstraint, SchemaDefaultKind,
        SchemaFieldCapabilities, SchemaFieldType, SchemaTarget, schema_draft_step::Action,
    };

    #[test]
    fn mysql_can_add_a_native_index_without_unlocking_columns_or_existing_indexes() {
        let available = SchemaAvailability::Available as i32;
        let snapshot = ReadSnapshotResponse {
            target: Some(SchemaTarget {
                name: "sample".into(),
                ..Default::default()
            }),
            columns: vec![SchemaColumn {
                name: "id".into(),
                declared_type: "INT".into(),
                nullable: Some(false),
                default_kind: SchemaDefaultKind::Absent as i32,
                properties: HashMap::from([("design_locked".into(), "true".into())]),
                ..Default::default()
            }],
            indexes: vec![SchemaIndex {
                name: "existing".into(),
                unique: Some(false),
                properties: HashMap::from([
                    ("index_type".into(), "BTREE".into()),
                    ("ignored".into(), "NO".into()),
                ]),
                parts: vec![SchemaIndexPart {
                    column: Some("id".into()),
                    properties: HashMap::from([("order".into(), "A".into())]),
                }],
                ..Default::default()
            }],
            field_capabilities: Some(SchemaFieldCapabilities {
                types: vec![SchemaFieldType {
                    kind: SchemaType::Integer as i32,
                    name: "INT".into(),
                    ..Default::default()
                }],
                structure_capabilities: vec![EDIT.into()],
                read_only: true,
                ..Default::default()
            }),
            actions: HashMap::from([("create_index".into(), available)]),
            coverage: HashMap::from([("indexes".into(), available)]),
            identity_evidence: Some("identity".into()),
            fingerprint: "snapshot".into(),
            ..Default::default()
        };
        let mut draft = Draft::from_snapshot(snapshot, Some("mysql"));
        let field = &draft.fields()[0];
        assert!(field.locked && draft.read_only());
        assert!(eligible_field(field, &draft));
        assert!(!draft.indexes().0[0].available_for_edit(&draft));
        let input = IndexInput {
            name: "new_index".into(),
            unique: true,
            parts: vec![PartInput {
                field: field.id,
                direction: Direction::Ascending,
                collation: None,
            }],
        };
        assert!(draft.edit_index(IndexEdit::Add(input)).unwrap());
        assert!(
            matches!(draft.submission().unwrap().action, Action::CreateIndex(index)
            if index.name == "new_index" && index.columns == ["id"])
        );
    }

    fn sqlite_key(column: Option<&str>, flavor: &str, key: bool) -> SchemaIndexPart {
        SchemaIndexPart {
            column: column.map(str::to_owned),
            properties: HashMap::from([
                ("sqlite.part_kind".to_owned(), flavor.to_owned()),
                ("sqlite.key".to_owned(), key.to_string()),
                ("descending".to_owned(), "false".to_owned()),
            ]),
        }
    }

    #[test]
    fn sqlite_key_members_exclude_auxiliary_rows_but_keep_opaque_native_definition() {
        let raw = "CREATE INDEX ix ON t (b, length(a)) WHERE a > 0";
        let original = SchemaIndex {
            name: "ix".to_owned(),
            unique: Some(false),
            properties: HashMap::from([
                ("sqlite.origin".to_owned(), "c".to_owned()),
                ("sqlite.partial".to_owned(), "true".to_owned()),
                ("predicate".to_owned(), "a > 0".to_owned()),
            ]),
            parts: vec![
                sqlite_key(Some("b"), "column", true),
                sqlite_key(None, "expression", true),
                sqlite_key(Some("a"), "column", false),
            ],
            native_definition: Some(raw.to_owned()),
        };
        let draft = Indexes::from_snapshot(
            &ReadSnapshotResponse {
                indexes: vec![original.clone()],
                ..Default::default()
            },
            &|name| match name {
                "a" => Some(41),
                "b" => Some(7),
                _ => None,
            },
        );
        let index = &draft.0[0];
        assert_eq!(index.parts.len(), 2);
        assert!(!draft.0[0].parts.iter().any(|part| part.field == Some(41)));
        assert_eq!(draft.dependency(7), Some("ix"));
        assert_eq!(draft.dependency(41), None);
        assert!(draft.opaque());
        assert!(index.protected);
        assert_eq!(index.source.as_deref(), Some(&original));
    }

    #[test]
    fn mariadb_foreign_key_prefix_protects_only_potential_supporting_indexes() {
        let snapshot = ReadSnapshotResponse {
            target: Some(SchemaTarget {
                catalog: "sample".to_owned(),
                name: "child".to_owned(),
                ..Default::default()
            }),
            constraints: vec![SchemaConstraint {
                kind: "FOREIGN KEY".to_owned(),
                columns: vec!["b".to_owned(), "a".to_owned()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let build = |columns: &[&str]| SchemaIndex {
            name: "candidate".to_owned(),
            unique: Some(false),
            properties: HashMap::from([
                ("index_type".to_owned(), "BTREE".to_owned()),
                ("ignored".to_owned(), "NO".to_owned()),
            ]),
            parts: columns
                .iter()
                .map(|column| SchemaIndexPart {
                    column: Some((*column).to_owned()),
                    properties: HashMap::from([("order".to_owned(), "A".to_owned())]),
                })
                .collect(),
            native_definition: None,
        };
        let resolve = |column: &str| match column {
            "a" => Some(1),
            "b" => Some(2),
            "payload" => Some(3),
            _ => None,
        };
        let supporting = Index::from_snapshot(&build(&["b", "a", "payload"]), &snapshot, &resolve);
        let unrelated = Index::from_snapshot(&build(&["a", "b"]), &snapshot, &resolve);
        assert!(supporting.protected);
        assert!(!unrelated.protected);
    }
}
