//! Constraint projection and a native editor for the locally supported keys.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::mem::size_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::{gio, glib, prelude::*};

use super::accessible_box;
use super::chrome::{ActionBar, ActionButton, DesignSplit};
use super::draft::{Draft, DraftError, FieldId, MAX_KEY_FIELDS, NAME_MAX_CHARS, Property};
use super::properties::{property_label, property_value};
use crate::icons;
use crate::{grid_style, l10n, layout};

const MAX_CONSTRAINTS: usize = 512;
static NEXT_UNIQUE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Primary,
    Unique,
    Foreign,
    Check,
    Unknown,
}

impl Kind {
    fn read(value: &str) -> Self {
        match value {
            "primary_key" | "PRIMARY KEY" => Self::Primary,
            "unique" | "UNIQUE" => Self::Unique,
            "foreign_key" | "FOREIGN KEY" => Self::Foreign,
            "check" | "CHECK" => Self::Check,
            _ => Self::Unknown,
        }
    }

    // These are SQL keywords. Keep unknown native kinds verbatim as well.
    fn display(self, original: &str) -> &str {
        match self {
            Self::Primary => "PRIMARY KEY",
            Self::Unique => "UNIQUE",
            Self::Foreign => "FOREIGN KEY",
            Self::Check => "CHECK",
            Self::Unknown => original,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ColumnRef {
    id: Option<FieldId>,
    raw: Option<String>,
}

impl ColumnRef {
    fn name<'a>(&'a self, draft: &'a Draft) -> &'a str {
        self.id
            .and_then(|id| draft.field(id))
            .map(|field| field.name.as_str())
            .or(self.raw.as_deref())
            .unwrap_or_else(|| l10n::t("table_design.key_implicit"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Constraint {
    kind: Kind,
    original_kind: String,
    name: Option<String>,
    columns: Vec<ColumnRef>,
    referenced: Vec<ColumnRef>,
    properties: BTreeMap<String, String>,
    self_reference: bool,
    local_id: Option<u64>,
}

impl Constraint {
    fn is_opaque(&self) -> bool {
        matches!(self.kind, Kind::Check | Kind::Unknown)
            || self.columns.iter().any(|column| column.id.is_none())
            || (self.kind == Kind::Foreign
                && (self.columns.len() != self.referenced.len()
                    || !self.properties.contains_key("referenced_table")
                    || (self.self_reference
                        && self
                            .referenced
                            .iter()
                            .any(|column| column.raw.is_some() && column.id.is_none()))))
    }

    fn refers_to(&self, id: FieldId) -> bool {
        self.columns
            .iter()
            .chain(&self.referenced)
            .any(|column| column.id == Some(id))
    }

    fn display_kind(&self) -> &str {
        self.kind.display(&self.original_kind)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Constraints(Vec<Constraint>);

pub(super) enum ConstraintEdit {
    PrimaryKey(Vec<FieldId>),
    Unique {
        row: Option<u64>,
        name: Option<String>,
        fields: Vec<FieldId>,
    },
    RemoveUnique(u64),
}

impl Constraints {
    pub(super) fn create_keys(
        &self,
        draft: &Draft,
    ) -> Result<Vec<crate::proto::services::v1::SchemaKey>, DraftError> {
        self.0
            .iter()
            .map(|item| {
                if item.kind != Kind::Unique || item.name.is_some() || item.local_id.is_none() {
                    return Err(DraftError::Invalid);
                }
                let columns = item
                    .columns
                    .iter()
                    .map(|column| {
                        column
                            .id
                            .and_then(|id| draft.field(id))
                            .map(|field| field.name.clone())
                            .ok_or(DraftError::Invalid)
                    })
                    .collect::<Result<_, _>>()?;
                Ok(crate::proto::services::v1::SchemaKey { columns })
            })
            .collect()
    }

    pub(super) fn from_snapshot(
        snapshot: &crate::proto::services::v1::ReadSnapshotResponse,
        resolve: &dyn Fn(&str) -> Option<FieldId>,
    ) -> Self {
        Self(
            snapshot
                .constraints
                .iter()
                .map(|item| {
                    let kind = Kind::read(&item.kind);
                    let self_reference = kind == Kind::Foreign
                        && snapshot.target.as_ref().is_some_and(|target| {
                            item.properties
                                .get("referenced_catalog")
                                .is_some_and(|catalog| catalog == &target.catalog)
                                && item.properties.get("referenced_schema")
                                    == target.schema.as_ref()
                                && item
                                    .properties
                                    .get("referenced_table")
                                    .is_some_and(|table| {
                                        if snapshot.options.contains_key("sqlite.object_type") {
                                            table.eq_ignore_ascii_case(&target.name)
                                        } else {
                                            table == &target.name
                                        }
                                    })
                        });
                    Constraint {
                        kind,
                        original_kind: item.kind.clone(),
                        name: item.name.clone(),
                        columns: item
                            .columns
                            .iter()
                            .map(|name| ColumnRef {
                                id: resolve(name),
                                raw: Some(name.clone()),
                            })
                            .collect(),
                        referenced: item
                            .referenced_columns
                            .iter()
                            .map(|part| ColumnRef {
                                id: part
                                    .name
                                    .as_deref()
                                    .filter(|_| self_reference)
                                    .and_then(resolve),
                                raw: part.name.clone(),
                            })
                            .collect(),
                        properties: item.properties.clone().into_iter().collect(),
                        self_reference,
                        local_id: None,
                    }
                })
                .collect(),
        )
    }

    pub(super) fn dependency(&self, id: FieldId) -> Option<&str> {
        self.0
            .iter()
            .filter(|constraint| constraint.kind != Kind::Primary)
            .find(|constraint| constraint.refers_to(id))
            .map(|constraint| {
                constraint
                    .name
                    .as_deref()
                    .unwrap_or_else(|| constraint.display_kind())
            })
    }

    pub(super) fn opaque(&self) -> bool {
        self.0.iter().any(Constraint::is_opaque)
    }

    pub(super) fn unique_name_in_use(&self, name: &str) -> bool {
        self.0.iter().any(|item| {
            item.kind == Kind::Unique
                && item
                    .name
                    .as_ref()
                    .is_some_and(|other| other.eq_ignore_ascii_case(name))
        })
    }

    pub(super) fn protects_primary_key(&self) -> bool {
        self.0.iter().any(|constraint| constraint.self_reference)
    }

    pub(super) fn bytes(&self, capacity: bool) -> usize {
        let text = |value: &String| {
            if capacity {
                value.capacity()
            } else {
                value.len()
            }
        };
        let refs = |columns: &Vec<ColumnRef>| {
            (if capacity {
                columns.capacity() * size_of::<ColumnRef>()
            } else {
                0
            }) + columns
                .iter()
                .filter_map(|column| column.raw.as_ref())
                .map(text)
                .sum::<usize>()
        };
        (if capacity {
            self.0.capacity() * size_of::<Constraint>()
        } else {
            0
        }) + self
            .0
            .iter()
            .map(|item| {
                text(&item.original_kind)
                    + item.name.as_ref().map_or(0, text)
                    + refs(&item.columns)
                    + refs(&item.referenced)
                    + item
                        .properties
                        .iter()
                        .map(|(key, value)| {
                            text(key)
                                + text(value)
                                + if capacity { 4 * size_of::<String>() } else { 0 }
                        })
                        .sum::<usize>()
            })
            .sum::<usize>()
    }

    pub(super) fn edit(&mut self, edit: ConstraintEdit, draft: &Draft) -> Result<(), DraftError> {
        if draft.read_only()
            || draft.snapshot().is_some()
            || !draft.structure_capability("constraint.unique")
        {
            return Err(DraftError::ReadOnly);
        }
        match edit {
            ConstraintEdit::PrimaryKey(_) => Err(DraftError::Invalid),
            ConstraintEdit::RemoveUnique(id) => {
                self.0.remove(self.local_unique_position(id)?);
                Ok(())
            }
            ConstraintEdit::Unique { row, name, fields } => {
                let position = row.map(|id| self.local_unique_position(id)).transpose()?;
                if position.is_none() && self.0.len() >= MAX_CONSTRAINTS {
                    return Err(DraftError::Limit);
                }
                if let Some(name) = &name {
                    if name.trim().is_empty()
                        || name.chars().count() > NAME_MAX_CHARS as usize
                        || name.contains('\0')
                    {
                        return Err(DraftError::Invalid);
                    }
                    if name.eq_ignore_ascii_case("PRIMARY")
                        || (draft.structure_capability("constraint.unique_names_share_indexes")
                            && draft.indexes().name_in_use(name))
                        || self.0.iter().enumerate().any(|(index, item)| {
                            Some(index) != position
                                && item
                                    .name
                                    .as_ref()
                                    .is_some_and(|other| other.eq_ignore_ascii_case(name))
                        })
                    {
                        return Err(DraftError::Duplicate);
                    }
                }
                if fields.is_empty() || fields.len() > MAX_KEY_FIELDS {
                    return Err(DraftError::Invalid);
                }
                let mut seen = HashSet::with_capacity(fields.len());
                let columns = fields
                    .into_iter()
                    .map(|id| {
                        if !seen.insert(id) {
                            return Err(DraftError::Duplicate);
                        }
                        if !key_field_allowed(draft, id) {
                            return Err(DraftError::Invalid);
                        }
                        Ok(ColumnRef {
                            id: Some(id),
                            raw: None,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let value = Constraint {
                    kind: Kind::Unique,
                    original_kind: "UNIQUE".into(),
                    name,
                    columns,
                    referenced: Vec::new(),
                    properties: BTreeMap::new(),
                    self_reference: false,
                    local_id: Some(
                        row.unwrap_or_else(|| NEXT_UNIQUE.fetch_add(1, Ordering::Relaxed)),
                    ),
                };
                if let Some(position) = position {
                    self.0[position] = value;
                } else {
                    self.0.push(value);
                }
                Ok(())
            }
        }
    }

    fn local_unique_position(&self, id: u64) -> Result<usize, DraftError> {
        self.0
            .iter()
            .position(|item| item.local_id == Some(id))
            .ok_or(DraftError::Stale)
    }
}

fn key_field_allowed(draft: &Draft, id: FieldId) -> bool {
    draft.field(id).is_some_and(|field| draft.key_field(field))
}

/// Native virtual table used by the two metadata subpages.
pub(super) struct StructureGrid<const N: usize> {
    pub(super) frame: gtk::Overlay,
    rows: gio::ListStore,
    selection: gtk::SingleSelection,
    columns: Vec<gtk::ColumnViewColumn>,
}

impl<const N: usize> StructureGrid<N> {
    pub(super) fn new(title: &str, headers: [&str; N]) -> Self {
        let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(rows.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        let view = grid_style::view(selection.clone());
        view.update_property(&[gtk::accessible::Property::Label(title)]);
        let columns = headers
            .iter()
            .enumerate()
            .map(|(index, title)| {
                let factory = gtk::SignalListItemFactory::new();
                factory.connect_setup(|_, item| {
                    if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                        item.set_child(Some(&grid_style::value_label()));
                    }
                });
                factory.connect_bind(move |_, item| {
                    let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                        return;
                    };
                    if let (Some(child), Some(row)) = (
                        item.child().and_downcast::<gtk::Label>(),
                        item.item().and_downcast::<glib::BoxedAnyObject>(),
                    ) {
                        let row = row.borrow::<[String; N]>();
                        child.set_label(&row[index]);
                        child.set_tooltip_text(Some(&row[index]));
                    }
                });
                let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
                column.set_resizable(true);
                column.set_expand(index + 1 == N);
                view.append_column(&column);
                column
            })
            .collect();
        view.append_column(&grid_style::resize_sentinel());
        let frame = grid_style::frame(&grid_style::viewport(&view));
        frame.set_vexpand(true);
        Self {
            frame,
            rows,
            selection,
            columns,
        }
    }

    pub(super) fn apply_metrics(&self, metrics: &layout::Metrics) {
        for column in &self.columns {
            column.set_fixed_width(metrics.column_width);
        }
    }

    pub(super) fn replace(&self, data: Vec<[String; N]>) {
        if self.rows.n_items() as usize == data.len()
            && data.iter().enumerate().all(|(index, row)| {
                self.rows
                    .item(index as u32)
                    .and_downcast::<glib::BoxedAnyObject>()
                    .is_some_and(|item| *item.borrow::<[String; N]>() == *row)
            })
        {
            return;
        }
        let selected = self.selection.selected();
        let rows = data
            .into_iter()
            .map(glib::BoxedAnyObject::new)
            .collect::<Vec<_>>();
        self.rows.splice(0, self.rows.n_items(), &rows);
        if selected < self.rows.n_items() {
            self.selection.set_selected(selected);
        }
    }
}

type EditConstraint = Rc<dyn Fn(ConstraintEdit) -> Result<bool, DraftError>>;
type Details = Vec<(String, String)>;

#[derive(Clone)]
struct Row {
    cells: [String; 3],
    details: Details,
    local_unique: Option<(u64, KeyDraft)>,
}

#[derive(Clone)]
struct FieldsChoice {
    id: FieldId,
    label: String,
}

#[derive(Clone, Default)]
struct KeyDraft {
    name: Option<String>,
    fields: Vec<FieldId>,
}

#[derive(Clone)]
struct Presentation {
    rows: Vec<Row>,
    selected: Option<usize>,
    primary: KeyDraft,
    primary_choices: Vec<FieldsChoice>,
    unique_choices: Vec<FieldsChoice>,
    primary_editable: bool,
    unique_editable: bool,
    frozen: bool,
}

pub(super) struct ConstraintPage {
    root: gtk::Box,
    grid: StructureGrid<3>,
    coverage: gtk::Label,
    detail: gtk::Grid,
    detail_group: gtk::Box,
    split: DesignSplit,
    toolbar: ActionBar,
    primary: ActionButton,
    add: ActionButton,
    modify: ActionButton,
    remove: ActionButton,
    current: Rc<RefCell<Option<Presentation>>>,
    editor: Rc<glib::WeakRef<gtk::Popover>>,
}

impl ConstraintPage {
    pub(super) fn new(edit: impl Fn(ConstraintEdit) -> Result<bool, DraftError> + 'static) -> Self {
        let root = accessible_box(
            gtk::Orientation::Vertical,
            gtk::AccessibleRole::Group,
            "table_design.constraints",
        );
        let grid = StructureGrid::new(
            l10n::t("table_design.constraint_grid"),
            [
                l10n::t("table_design.field_name"),
                l10n::t("table_design.constraint_type"),
                l10n::t("table_design.fields"),
            ],
        );
        let coverage = property_label("");
        coverage.add_css_class("design-property-note");
        let toolbar = ActionBar::new(l10n::t("table_design.constraint_actions"));
        let primary = ActionButton::new(
            "document-edit-symbolic",
            l10n::t("table_design.edit_primary"),
        );
        let add = ActionButton::new(icons::ADD_ROW, l10n::t("table_design.add_unique"));
        let modify = ActionButton::new(
            "document-edit-symbolic",
            l10n::t("table_design.edit_unique"),
        );
        let remove = ActionButton::new(icons::DELETE_ROWS, l10n::t("table_design.remove_unique"));
        for button in [&add, &primary, &modify, &remove] {
            button.widget().set_visible(false);
            toolbar.append(button.widget());
        }
        let upper = gtk::Box::new(gtk::Orientation::Vertical, 0);
        upper.append(&grid.frame);
        upper.append(toolbar.widget());

        let detail_group = accessible_box(
            gtk::Orientation::Vertical,
            gtk::AccessibleRole::Group,
            "table_design.constraint_details",
        );
        let title = property_value(l10n::t("table_design.constraint_details"));
        title.set_selectable(false);
        title.add_css_class("heading");
        detail_group.append(&title);
        detail_group.append(&coverage);
        let detail = gtk::Grid::new();
        detail_group.append(&detail);
        let details_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&detail_group)
            .build();
        let split = DesignSplit::new(&upper, &details_scroll, l10n::t("table_design.constraints"));
        root.append(split.widget());
        let current: Rc<RefCell<Option<Presentation>>> = Rc::new(RefCell::new(None));
        let weak_detail = detail.downgrade();
        let (weak_modify, weak_remove) = (modify.widget().downgrade(), remove.widget().downgrade());
        let read = Rc::downgrade(&current);
        grid.selection.connect_selected_notify(move |selection| {
            if let (Some(current), Some(detail), Some(modify), Some(remove)) = (
                read.upgrade(),
                weak_detail.upgrade(),
                weak_modify.upgrade(),
                weak_remove.upgrade(),
            ) && let Some(presentation) = current.borrow_mut().as_mut()
            {
                presentation.selected = Some(selection.selected() as usize);
                sync_detail(&detail, &modify, &remove, presentation);
            }
        });
        let edit: EditConstraint = Rc::new(edit);
        let editor = Rc::new(glib::WeakRef::<gtk::Popover>::new());
        for (button, action) in [
            (&primary, KeyAction::Primary),
            (&add, KeyAction::Add),
            (&modify, KeyAction::Modify),
        ] {
            let read = Rc::downgrade(&current);
            let edit = edit.clone();
            let editor = editor.clone();
            button.widget().connect_clicked(move |button| {
                let Some(current) = read.upgrade() else {
                    return;
                };
                let state = current.borrow();
                let Some(state) = state.as_ref() else {
                    return;
                };
                let Some(projection) = action.editor(state) else {
                    return;
                };
                if let Some(popover) = editor.upgrade() {
                    popover.popdown();
                }
                editor.set(Some(&key_editor(button, action, projection, &edit)));
            });
        }
        {
            let read = Rc::downgrade(&current);
            remove.widget().connect_clicked(move |_| {
                let Some(current) = read.upgrade() else {
                    return;
                };
                let row = current
                    .borrow()
                    .as_ref()
                    .and_then(Presentation::selected_unique);
                if let Some((row, _)) = row {
                    let _ = edit(ConstraintEdit::RemoveUnique(row));
                }
            });
        }
        Self {
            root,
            grid,
            coverage,
            detail,
            detail_group,
            split,
            toolbar,
            primary,
            add,
            modify,
            remove,
            current,
            editor,
        }
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(super) fn apply_metrics(&self, metrics: &layout::Metrics) {
        self.grid.apply_metrics(metrics);
        self.split.apply_metrics(metrics);
        self.toolbar.apply_metrics(metrics);
        for button in [&self.add, &self.primary, &self.modify, &self.remove] {
            button.apply_metrics(metrics);
        }
        self.detail
            .set_row_spacing(metrics.design_property_row_gap as u32);
        self.detail
            .set_column_spacing(metrics.design_property_col_gap as u32);
        let padding = metrics.design_property_padding;
        self.detail_group.set_margin_top(padding);
        self.detail_group.set_margin_bottom(padding);
        self.detail_group.set_margin_start(padding);
        self.detail_group.set_margin_end(padding);
        self.detail_group
            .set_spacing(metrics.design_property_row_gap);
    }

    pub(super) fn dismiss_editor(&self) {
        if let Some(popover) = self.editor.upgrade() {
            popover.popdown();
        }
    }

    pub(super) fn render(&self, draft: &Draft, frozen: bool) {
        let selected = self.grid.selection.selected() as usize;
        let mut primary_fields = draft
            .fields()
            .iter()
            .filter_map(|field| field.primary_key.map(|rank| (rank, field.id)))
            .collect::<Vec<_>>();
        primary_fields.sort_unstable();
        let primary = KeyDraft {
            name: None,
            fields: primary_fields.into_iter().map(|(_, id)| id).collect(),
        };
        let constraints = &draft.constraints().0;
        let choices = |primary: bool| {
            draft
                .fields()
                .iter()
                .filter(|field| {
                    key_field_allowed(draft, field.id)
                        && (!primary || draft.can_edit(field.id, Property::PrimaryKey))
                })
                .map(|field| FieldsChoice {
                    id: field.id,
                    label: field.name.clone(),
                })
                .collect::<Vec<_>>()
        };
        let primary_choices = choices(true);
        let unique_choices = choices(false);
        let primary_available = draft.structure_capability("constraint.primary_key");
        let primary_editable = primary_available && draft.can_set_primary_key();
        let unique_editable = !draft.read_only()
            && draft.snapshot().is_none()
            && draft.structure_capability("constraint.unique");
        let original_primary = constraints.iter().find(|item| item.kind == Kind::Primary);
        let mut rows = Vec::new();
        let incomplete_primary = original_primary.is_some_and(|item| item.is_opaque());
        if !primary.fields.is_empty() || incomplete_primary {
            let columns = if incomplete_primary {
                original_primary
                    .into_iter()
                    .flat_map(|item| &item.columns)
                    .map(|column| column.name(draft))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                primary
                    .fields
                    .iter()
                    .filter_map(|id| draft.field(*id))
                    .map(|field| field.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            rows.push(Row {
                cells: [
                    original_primary
                        .and_then(|item| item.name.as_ref())
                        .cloned()
                        .unwrap_or_else(|| l10n::t("table_design.primary").to_owned()),
                    "PRIMARY KEY".into(),
                    columns,
                ],
                details: original_primary
                    .map_or_else(Vec::new, |item| constraint_details(item, draft)),
                local_unique: None,
            });
        }
        for constraint in constraints.iter().filter(|item| item.kind != Kind::Primary) {
            rows.push(Row {
                cells: [
                    constraint
                        .name
                        .clone()
                        .unwrap_or_else(|| l10n::t("table_design.unnamed").to_owned()),
                    constraint.display_kind().to_owned(),
                    constraint
                        .columns
                        .iter()
                        .map(|column| column.name(draft))
                        .collect::<Vec<_>>()
                        .join(", "),
                ],
                details: constraint_details(constraint, draft),
                local_unique: constraint.local_id.map(|id| {
                    (
                        id,
                        KeyDraft {
                            name: constraint.name.clone(),
                            fields: constraint
                                .columns
                                .iter()
                                .filter_map(|column| column.id)
                                .collect(),
                        },
                    )
                }),
            });
        }
        let presentation = Presentation {
            rows,
            selected: Some(selected),
            primary,
            primary_choices,
            unique_choices,
            primary_editable,
            unique_editable,
            frozen,
        };
        self.primary.widget().set_visible(primary_available);
        self.primary.set_reason(
            (frozen || !primary_editable || presentation.primary_choices.is_empty())
                .then(|| l10n::t("table_design.protected")),
        );
        self.add.widget().set_visible(unique_editable);
        self.add.set_reason(
            (frozen || presentation.unique_choices.is_empty())
                .then(|| l10n::t("table_design.select_field")),
        );
        self.coverage.set_label(
            if draft.snapshot().is_some_and(|snapshot| {
                !draft.coverage_available("constraints")
                    || snapshot.coverage.contains_key("constraint_declarations")
                        && !draft.coverage_available("constraint_declarations")
            }) {
                l10n::t("table_design.partial_constraints")
            } else if presentation.rows.is_empty() {
                l10n::t("table_design.constraints_empty")
            } else {
                ""
            },
        );
        self.coverage.set_visible(!self.coverage.label().is_empty());
        let data = presentation
            .rows
            .iter()
            .map(|row| row.cells.clone())
            .collect();
        *self.current.borrow_mut() = Some(presentation);
        self.grid.replace(data);
        if let Some(presentation) = self.current.borrow().as_ref() {
            sync_detail(
                &self.detail,
                self.modify.widget(),
                self.remove.widget(),
                presentation,
            );
        }
    }
}

fn constraint_details(item: &Constraint, draft: &Draft) -> Details {
    let mut details = Vec::new();
    if item.kind == Kind::Foreign {
        let target = [
            "referenced_catalog",
            "referenced_schema",
            "referenced_table",
        ]
        .into_iter()
        .filter_map(|key| item.properties.get(key).map(String::as_str))
        .collect::<Vec<_>>();
        details.push((
            l10n::t("table_design.referenced_table").into(),
            if target.is_empty() {
                l10n::t("table_design.unknown").into()
            } else {
                target.join(".")
            },
        ));
        if !item.columns.is_empty() {
            let mapping = item
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    let referenced = item
                        .referenced
                        .get(index)
                        .map_or_else(|| l10n::t("table_design.unknown"), |part| part.name(draft));
                    format!("{} → {referenced}", column.name(draft))
                })
                .collect::<Vec<_>>();
            details.push((
                l10n::t("table_design.key_mapping").into(),
                mapping.join(", "),
            ));
        }
    }
    if item.kind == Kind::Foreign {
        for (key, title) in [
            ("on_update", "table_design.on_update"),
            ("on_delete", "table_design.on_delete"),
        ] {
            if !item.properties.contains_key(key) {
                details.push((
                    l10n::t(title).into(),
                    l10n::t("table_design.unknown").into(),
                ));
            }
        }
    }
    if item.kind == Kind::Check && !item.properties.contains_key("expression") {
        details.push((
            l10n::t("table_design.check_expression").into(),
            l10n::t("table_design.unknown").into(),
        ));
    }
    for (key, value) in &item.properties {
        let title = match key.as_str() {
            "referenced_catalog" | "referenced_schema" | "referenced_table" => continue,
            "expression" => l10n::t("table_design.check_expression"),
            "on_update" => l10n::t("table_design.on_update"),
            "on_delete" => l10n::t("table_design.on_delete"),
            "match" | "sqlite.effective_match" => l10n::t("table_design.key_match"),
            _ => key,
        };
        details.push((title.into(), value.clone()));
    }
    details
}

impl Presentation {
    fn selected_unique(&self) -> Option<(u64, KeyDraft)> {
        if self.frozen || !self.unique_editable {
            return None;
        }
        self.rows.get(self.selected?)?.local_unique.clone()
    }
}

fn sync_detail(
    detail: &gtk::Grid,
    modify: &gtk::Button,
    remove: &gtk::Button,
    state: &Presentation,
) {
    let selected = state.selected.and_then(|index| state.rows.get(index));
    let show_actions = selected.is_some_and(|row| row.local_unique.is_some());
    let editable = state.selected_unique().is_some();
    for button in [modify, remove] {
        button.set_visible(show_actions);
        button.set_sensitive(editable);
        button.set_tooltip_text(
            (show_actions && !editable).then(|| l10n::t("table_design.protected")),
        );
    }
    while let Some(child) = detail.first_child() {
        detail.remove(&child);
    }
    if let Some(row) = selected {
        let mut fields = vec![
            (l10n::t("table_design.field_name"), row.cells[0].as_str()),
            (
                l10n::t("table_design.constraint_type"),
                row.cells[1].as_str(),
            ),
        ];
        if matches!(row.cells[1].as_str(), "PRIMARY KEY" | "UNIQUE") {
            fields.push((l10n::t("table_design.key_order"), &row.cells[2]));
        }
        fields.extend(
            row.details
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
        for (index, (key, value)) in fields.into_iter().enumerate() {
            let title = property_label(key);
            title.set_width_request(layout::metrics().design_property_label_width);
            let label = property_value(value);
            label.set_hexpand(true);
            detail.attach(&title, 0, index as i32, 1, 1);
            detail.attach(&label, 1, index as i32, 1, 1);
        }
    } else {
        let prompt = property_label(l10n::t("table_design.constraint_select"));
        prompt.add_css_class("design-property-note");
        detail.attach(&prompt, 0, 0, 2, 1);
    }
}

pub(super) fn local_button(key: &'static str) -> gtk::Button {
    let button = gtk::Button::with_label(l10n::t(key));
    button.add_css_class("query-control");
    button
}

pub(super) fn bind_accessible(widget: &impl IsA<gtk::Accessible>, key: &'static str) {
    widget.update_property(&[gtk::accessible::Property::Label(l10n::t(key))]);
}

pub(super) fn open_editor(anchor: &gtk::Button, content: &impl IsA<gtk::Widget>) -> gtk::Popover {
    let popover = gtk::Popover::builder()
        .autohide(true)
        .position(gtk::PositionType::Bottom)
        .child(content)
        .build();
    popover.set_parent(anchor);
    popover.connect_closed(|popover| {
        let weak = popover.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(popover) = weak.upgrade().filter(|p| p.parent().is_some()) {
                popover.unparent();
            }
        });
    });
    popover
}

#[derive(Clone, Copy)]
enum KeyAction {
    Primary,
    Add,
    Modify,
}

struct KeyEditorState {
    key: KeyDraft,
    choices: Vec<FieldsChoice>,
    row: Option<u64>,
}

impl KeyAction {
    fn editor(self, state: &Presentation) -> Option<KeyEditorState> {
        if state.frozen {
            return None;
        }
        match self {
            Self::Primary if state.primary_editable => Some(KeyEditorState {
                key: state.primary.clone(),
                choices: state.primary_choices.clone(),
                row: None,
            }),
            Self::Add if state.unique_editable => Some(KeyEditorState {
                key: KeyDraft::default(),
                choices: state.unique_choices.clone(),
                row: None,
            }),
            Self::Modify => state.selected_unique().map(|(row, key)| KeyEditorState {
                key,
                choices: state.unique_choices.clone(),
                row: Some(row),
            }),
            _ => None,
        }
    }
}

struct OrderControls {
    choices: Vec<FieldsChoice>,
    remaining: RefCell<Vec<FieldId>>,
    keys: RefCell<Vec<FieldId>>,
    available: gtk::DropDown,
    ordering: gtk::StringList,
    selection: gtk::SingleSelection,
    add: gtk::Button,
    remove: gtk::Button,
    up: gtk::Button,
    down: gtk::Button,
    changing: Cell<bool>,
}

impl OrderControls {
    fn sync(&self, selected: u32) {
        self.changing.set(true);
        let keys = self.keys.borrow();
        let mut remaining = self.remaining.borrow_mut();
        remaining.clear();
        let available = self
            .choices
            .iter()
            .filter_map(|choice| {
                if keys.contains(&choice.id) {
                    return None;
                }
                remaining.push(choice.id);
                Some(choice.label.as_str())
            })
            .collect::<Vec<_>>();
        self.available
            .set_model(Some(&gtk::StringList::new(&available)));
        self.add
            .set_sensitive(!remaining.is_empty() && keys.len() < MAX_KEY_FIELDS);
        self.add.set_tooltip_text(
            (keys.len() >= MAX_KEY_FIELDS).then(|| l10n::t("table_design.error_limit")),
        );
        let names = keys
            .iter()
            .filter_map(|id| {
                self.choices
                    .iter()
                    .find(|choice| choice.id == *id)
                    .map(|choice| choice.label.as_str())
            })
            .collect::<Vec<_>>();
        self.ordering.splice(0, self.ordering.n_items(), &names);
        self.selection.set_selected(selected);
        drop(keys);
        self.changing.set(false);
        self.sync_actions();
    }

    fn sync_actions(&self) {
        if self.changing.get() {
            return;
        }
        let length = self.keys.borrow().len();
        let index = self.selection.selected() as usize;
        self.remove.set_sensitive(index < length);
        self.up.set_sensitive(index > 0 && index < length);
        self.down
            .set_sensitive(index < length && index + 1 < length);
    }

    fn add_selected(&self) {
        let position = self.available.selected() as usize;
        let id = self.remaining.borrow().get(position).copied();
        if let Some(id) = id {
            let mut keys = self.keys.borrow_mut();
            if keys.len() >= MAX_KEY_FIELDS {
                return;
            }
            keys.push(id);
            let position = (keys.len() - 1) as u32;
            drop(keys);
            self.sync(position);
        }
    }

    fn remove_selected(&self) {
        let index = self.selection.selected() as usize;
        let mut keys = self.keys.borrow_mut();
        if index < keys.len() {
            keys.remove(index);
            let position = index.min(keys.len().saturating_sub(1)) as u32;
            drop(keys);
            self.sync(position);
        }
    }

    fn move_selected(&self, offset: isize) {
        let index = self.selection.selected() as usize;
        let mut keys = self.keys.borrow_mut();
        if let Some(other) = index.checked_add_signed(offset)
            && index < keys.len()
            && other < keys.len()
        {
            keys.swap(index, other);
            drop(keys);
            self.sync(other as u32);
        }
    }
}

fn key_editor(
    anchor: &gtk::Button,
    action: KeyAction,
    state: KeyEditorState,
    edit: &EditConstraint,
) -> gtk::Popover {
    let KeyEditorState { key, choices, row } = state;
    let metrics = layout::metrics();
    let content = gtk::Box::new(gtk::Orientation::Vertical, metrics.gap_sm);
    let name = gtk::Entry::builder()
        .max_length(NAME_MAX_CHARS)
        .placeholder_text(l10n::t("table_design.key_name"))
        .build();
    bind_accessible(&name, "table_design.key_name");
    name.set_text(key.name.as_deref().unwrap_or_default());
    if !matches!(action, KeyAction::Primary) {
        content.append(&name);
    }
    let caption = gtk::Label::new(Some(l10n::t("table_design.key_fields")));
    caption.set_xalign(0.0);
    content.append(&caption);
    let choose_row = gtk::Box::new(gtk::Orientation::Horizontal, metrics.gap_sm);
    let available = gtk::DropDown::from_strings(&[]);
    bind_accessible(&available, "table_design.key_fields");
    available.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        caption.upcast_ref()
    ])]);
    available.add_css_class("query-control");
    available.add_css_class("sql-tool-picker");
    available.set_hexpand(true);
    let add = local_button("table_design.key_add_field");
    choose_row.append(&available);
    choose_row.append(&add);
    content.append(&choose_row);
    let ordering = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::new(Some(ordering.clone()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&grid_style::value_label()));
        }
    });
    factory.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let (Some(row), Some(value)) = (
                item.child().and_downcast::<gtk::Label>(),
                item.item().and_downcast::<gtk::StringObject>(),
            )
        {
            row.set_label(&value.string());
        }
    });
    let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
    bind_accessible(&list, "table_design.key_order");
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(metrics.query_menu_max_height)
        .child(&list)
        .build();
    content.append(&scroll);
    let order_buttons = gtk::Box::new(gtk::Orientation::Horizontal, metrics.gap_sm);
    let up = local_button("table_design.key_up");
    let down = local_button("table_design.key_down");
    let remove = local_button("table_design.key_remove");
    for button in [&up, &down, &remove] {
        order_buttons.append(button);
    }
    content.append(&order_buttons);
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    content.append(&error);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, metrics.gap_sm);
    actions.set_halign(gtk::Align::End);
    let cancel = local_button("table_design.draft_cancel");
    let apply = local_button("table_design.draft_apply");
    actions.append(&cancel);
    actions.append(&apply);
    content.append(&actions);

    let controls = Rc::new(OrderControls {
        choices,
        keys: RefCell::new(key.fields),
        remaining: RefCell::new(Vec::new()),
        available,
        ordering,
        selection,
        add,
        remove,
        up,
        down,
        changing: Cell::new(false),
    });
    controls.sync(0);
    let weak = Rc::downgrade(&controls);
    controls.selection.connect_selected_notify(move |_| {
        if let Some(controls) = weak.upgrade() {
            controls.sync_actions();
        }
    });
    let weak = Rc::downgrade(&controls);
    controls.add.connect_clicked(move |_| {
        if let Some(controls) = weak.upgrade() {
            controls.add_selected();
        }
    });
    let weak = Rc::downgrade(&controls);
    controls.remove.connect_clicked(move |_| {
        if let Some(controls) = weak.upgrade() {
            controls.remove_selected();
        }
    });
    for (button, offset) in [(&controls.up, -1), (&controls.down, 1)] {
        let weak = Rc::downgrade(&controls);
        button.connect_clicked(move |_| {
            if let Some(controls) = weak.upgrade() {
                controls.move_selected(offset);
            }
        });
    }
    let popover = open_editor(anchor, &content);
    let weak = popover.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(popover) = weak.upgrade() {
            popover.popdown();
        }
    });
    let weak = popover.downgrade();
    let edit = edit.clone();
    apply.connect_clicked(move |_| {
        let fields = controls.keys.borrow().clone();
        let edit_value = match action {
            KeyAction::Primary => ConstraintEdit::PrimaryKey(fields),
            _ => {
                let name = name.text();
                ConstraintEdit::Unique {
                    row,
                    name: (!name.is_empty()).then(|| name.to_string()),
                    fields,
                }
            }
        };
        match edit(edit_value) {
            Ok(_) => {
                if let Some(popover) = weak.upgrade() {
                    popover.popdown();
                }
            }
            Err(reason) => {
                error.set_label(reason.message());
                error.set_visible(true);
            }
        }
    });
    popover.popup();
    popover
}
