//! Native property editors for one selected field of a local structure draft.

use super::draft::{
    Draft, DraftError, Field, FieldDefault, FieldEdit, FieldId, Literal, NAME_MAX_CHARS, Property,
    VALUE_MAX_CHARS,
};
use crate::{l10n, layout};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

type Edit = dyn Fn(FieldId, FieldEdit) -> Result<bool, DraftError>;

#[derive(PartialEq, Eq)]
struct Presentation {
    field: Field,
    fields_in_key: usize,
    editable: Vec<Property>,
    types: Vec<(String, i32)>,
    native: Vec<(String, String)>,
    read_only: bool,
    unknown_default_origin: bool,
}

impl Presentation {
    fn can_edit(&self, property: Property) -> bool {
        self.editable.contains(&property)
    }
}

pub(super) struct FieldProperties(Rc<Inner>);

struct Inner {
    root: gtk::Box,
    form: gtk::Grid,
    status: gtk::Label,
    presentation: RefCell<Option<Presentation>>,
    epoch: Cell<u64>,
    pending: RefCell<BTreeSet<i32>>,
    edit: Box<Edit>,
    pending_changed: Box<dyn Fn()>,
}

impl FieldProperties {
    pub(super) fn new(
        edit: impl Fn(FieldId, FieldEdit) -> Result<bool, DraftError> + 'static,
        pending_changed: impl Fn() + 'static,
    ) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        root.add_css_class("table-design-properties");
        let title = l10n::t("table_design.field_properties");
        root.update_property(&[gtk::accessible::Property::Label(title)]);
        let title = label(title);
        title.add_css_class("heading");
        root.append(&title);
        let form = gtk::Grid::new();
        root.append(&form);
        let status = label("");
        status.add_css_class("error");
        status.set_visible(false);
        root.append(&status);

        let this = Self(Rc::new(Inner {
            root,
            form,
            status,
            presentation: RefCell::new(None),
            epoch: Cell::new(0),
            pending: RefCell::new(BTreeSet::new()),
            edit: Box::new(edit),
            pending_changed: Box::new(pending_changed),
        }));
        this.0.empty();
        this.apply_metrics();
        this
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    pub(super) fn apply_metrics(&self) {
        let gap = layout::gap(layout::Gap::Sm);
        let margin = layout::gap(layout::Gap::Md);
        self.0.root.set_spacing(gap);
        self.0.root.set_margin_top(margin);
        self.0.root.set_margin_bottom(margin);
        self.0.root.set_margin_start(margin);
        self.0.root.set_margin_end(margin);
        self.0.form.set_row_spacing(gap as u32);
        self.0.form.set_column_spacing(margin as u32);
    }

    pub(super) fn has_pending_edit(&self) -> bool {
        !self.0.pending.borrow().is_empty()
    }

    pub(super) fn commit_pending(&self) -> bool {
        self.0.commit_pending()
    }

    pub(super) fn set_field(&self, draft: Option<&Draft>, selected: Option<FieldId>) {
        let next = draft.zip(selected).and_then(|(draft, id)| {
            let field = draft.field(id)?;
            let editable = [
                Property::Name,
                Property::Type,
                Property::Nullable,
                Property::PrimaryKey,
                Property::Identity,
                Property::Default,
                Property::DefaultExpression,
                Property::Length,
                Property::Precision,
                Property::Scale,
                Property::CharacterSet,
                Property::Collation,
                Property::Comment,
            ]
            .into_iter()
            .filter(|property| draft.can_edit(id, *property))
            .collect();
            Some(Presentation {
                field: field.clone(),
                fields_in_key: draft.primary_key_count(),
                editable,
                types: draft
                    .types()
                    .iter()
                    .map(|spec| (spec.name.clone(), spec.kind))
                    .collect(),
                native: draft
                    .native_attributes(id)
                    .into_iter()
                    .flatten()
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect(),
                read_only: draft.read_only(),
                unknown_default_origin: draft.unknown_default_origin(id),
            })
        });
        if *self.0.presentation.borrow() == next {
            return;
        }
        let same_field = self
            .0
            .presentation
            .borrow()
            .as_ref()
            .zip(next.as_ref())
            .is_some_and(|(old, new)| old.field.id == new.field.id);
        // Keep the active editor and its input until the user resolves it.
        // The next successful commit publishes a fresh model presentation.
        if same_field && self.has_pending_edit() {
            return;
        }
        let focused_property = self
            .0
            .form
            .focus_child()
            .filter(|_| same_field)
            .map(|widget| widget.widget_name());
        self.0.epoch.set(self.0.epoch.get().wrapping_add(1));
        while let Some(child) = self.0.form.first_child() {
            self.0.form.remove(&child);
        }
        let had_pending = !self.0.pending.borrow().is_empty();
        self.0.pending.borrow_mut().clear();
        self.0.set_status(None);
        if let Some(presentation) = &next {
            self.0.render(presentation);
        } else {
            self.0.empty();
        }
        *self.0.presentation.borrow_mut() = next;
        if let Some(property) = focused_property {
            let mut child = self.0.form.first_child();
            while let Some(widget) = child {
                if widget.widget_name() == property {
                    widget.grab_focus();
                    break;
                }
                child = widget.next_sibling();
            }
        }
        if had_pending {
            (self.0.pending_changed)();
        }
    }
}

fn label(text: &str) -> gtk::Label {
    let display = if text.contains('\0') {
        std::borrow::Cow::Owned(text.replace('\0', "␀"))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let label = gtk::Label::new(Some(&display));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

fn accessible(widget: &impl IsA<gtk::Widget>, text: &str) {
    widget
        .as_ref()
        .update_property(&[gtk::accessible::Property::Label(text)]);
}

struct Form<'a> {
    inner: &'a Rc<Inner>,
    id: FieldId,
    row: i32,
}

impl Inner {
    fn empty(&self) {
        let empty = label(l10n::t("table_design.field_no_selection"));
        empty.add_css_class("dim-label");
        self.form.attach(&empty, 0, 0, 2, 1);
    }

    fn commit_pending(&self) -> bool {
        let pending: Vec<_> = self.pending.borrow().iter().copied().collect();
        for row in pending {
            if let Some(entry) = self.form.child_at(1, row).and_downcast::<gtk::Entry>() {
                entry.emit_activate();
            }
        }
        self.pending.borrow().is_empty()
    }

    fn set_status(&self, error: Option<DraftError>) {
        self.status.set_text(error.map_or("", DraftError::message));
        self.status.set_visible(error.is_some());
    }

    fn pending(&self, row: i32, changed: bool) {
        let transitioned = {
            let mut pending = self.pending.borrow_mut();
            if changed {
                pending.insert(row)
            } else {
                pending.remove(&row)
            }
        };
        if transitioned {
            (self.pending_changed)();
        }
    }

    fn render(self: &Rc<Self>, view: &Presentation) {
        let field = &view.field;
        let mut form = Form {
            inner: self,
            id: field.id,
            row: 0,
        };
        if field.locked || view.read_only {
            form.note(l10n::t("table_design.field_locked"));
        }
        form.text(
            "table_design.field_name",
            &field.name,
            view.can_edit(Property::Name),
            NAME_MAX_CHARS,
            |value| Ok(FieldEdit::Name(value)),
        );
        if view.can_edit(Property::Type) {
            let mut items = vec![(field.declared_type.clone(), None)];
            items.extend(
                view.types
                    .iter()
                    .filter(|(_, kind)| Some(*kind) != field.type_kind)
                    .map(|(name, kind)| (name.clone(), Some(FieldEdit::Type(*kind)))),
            );
            form.options("table_design.field_type", items, 0);
        } else {
            form.value("table_design.field_type", &field.declared_type);
        }
        if view.can_edit(Property::PrimaryKey) {
            let slots = view.fields_in_key + usize::from(field.primary_key.is_none());
            let mut items = vec![("—".to_owned(), Some(FieldEdit::PrimaryKey(None)))];
            items.extend(
                (1..=slots)
                    .map(|order| (order.to_string(), Some(FieldEdit::PrimaryKey(Some(order))))),
            );
            form.options(
                "table_design.field_pk",
                items,
                field.primary_key.unwrap_or(0),
            );
        } else {
            let order = field
                .primary_key
                .map_or_else(|| "—".to_owned(), |n| n.to_string());
            form.value("table_design.field_pk", &order);
        }
        form.toggle(
            "table_design.field_not_null",
            field.nullable.map(|nullable| !nullable),
            view.can_edit(Property::Nullable),
            |non_null| FieldEdit::Nullable(!non_null),
        );
        if field.identity == Some(true) || view.can_edit(Property::Identity) {
            form.toggle(
                "table_design.field_identity",
                field.identity,
                view.can_edit(Property::Identity),
                FieldEdit::Identity,
            );
        }
        form.defaults(view);
        if view.unknown_default_origin {
            form.note(l10n::t("table_design.default_origin_unknown"));
        }
        for (key, value, property, edit) in [
            (
                "table_design.field_length",
                field.length,
                Property::Length,
                FieldEdit::Length as fn(_) -> _,
            ),
            (
                "table_design.field_precision",
                field.precision,
                Property::Precision,
                FieldEdit::Precision,
            ),
            (
                "table_design.field_scale",
                field.scale,
                Property::Scale,
                FieldEdit::Scale,
            ),
        ] {
            let editable = view.can_edit(property);
            if value.is_some() || editable {
                let initial = value.map_or_else(String::new, |value| value.to_string());
                form.text(key, &initial, editable, VALUE_MAX_CHARS, move |value| {
                    let value = value.trim();
                    if value.is_empty() {
                        Ok(edit(None))
                    } else {
                        value
                            .parse::<u32>()
                            .map(|value| edit(Some(value)))
                            .map_err(|_| DraftError::Invalid)
                    }
                });
            }
        }
        for (key, value, property, edit) in [
            (
                "table_design.field_charset",
                field.character_set.as_deref(),
                Property::CharacterSet,
                FieldEdit::CharacterSet as fn(_) -> _,
            ),
            (
                "table_design.field_collation",
                field.collation.as_deref(),
                Property::Collation,
                FieldEdit::Collation,
            ),
            (
                "table_design.field_comment",
                field.comment.as_deref(),
                Property::Comment,
                FieldEdit::Comment,
            ),
        ] {
            let editable = view.can_edit(property);
            if value.is_some() || editable {
                form.text(
                    key,
                    value.unwrap_or(""),
                    editable,
                    VALUE_MAX_CHARS,
                    move |value| Ok(edit((!value.is_empty()).then_some(value))),
                );
            }
        }
        for (key, value) in &view.native {
            if key == "generation_expression" {
                form.value("table_design.field_generated", value);
            }
        }
        let native = view
            .native
            .iter()
            .filter(|(key, _)| key != "generation_expression")
            .map(|(key, value)| format!("{key} = {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        if !native.is_empty() {
            form.value("table_design.field_native", &native);
        }
    }
}

impl Form<'_> {
    fn attach(&mut self, key: &'static str, control: &impl IsA<gtk::Widget>) {
        let name = l10n::t(key);
        let title = label(name);
        control.set_hexpand(true);
        control.set_widget_name(key);
        accessible(control, name);
        control
            .as_ref()
            .update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
        self.inner.form.attach(&title, 0, self.row, 1, 1);
        self.inner.form.attach(control, 1, self.row, 1, 1);
        self.row += 1;
    }

    fn note(&mut self, note: &str) {
        let label = label(note);
        label.add_css_class("dim-label");
        self.inner.form.attach(&label, 0, self.row, 2, 1);
        self.row += 1;
    }

    fn value(&mut self, key: &'static str, value: &str) {
        let text = label(value);
        text.set_selectable(true);
        self.attach(key, &text);
    }

    fn text(
        &mut self,
        key: &'static str,
        initial: &str,
        editable: bool,
        max_chars: i32,
        parse: impl Fn(String) -> Result<FieldEdit, DraftError> + 'static,
    ) {
        if !editable || initial.contains('\0') {
            self.value(key, initial);
            return;
        }
        // Long source values are kept intact until an explicit replacement.
        // Assigning an entry limit before inserting the original can truncate it.
        let entry = gtk::Entry::new();
        entry.set_width_chars(1);
        entry.set_text(initial);
        if initial.chars().count() <= max_chars as usize {
            entry.set_max_length(max_chars);
        }
        let row = self.row;
        let epoch = self.inner.epoch.get();
        let id = self.id;
        let initial = Rc::new(RefCell::new(entry.text().to_string()));
        let commit = {
            let weak = Rc::downgrade(self.inner);
            let initial = initial.clone();
            Rc::new(move |entry: &gtk::Entry| {
                let Some(inner) = weak.upgrade().filter(|inner| inner.epoch.get() == epoch) else {
                    return;
                };
                let text = entry.text().to_string();
                if *initial.borrow() == text {
                    return;
                }
                match parse(text.clone()).and_then(|edit| (inner.edit)(id, edit)) {
                    Ok(_) => {
                        *initial.borrow_mut() = text;
                        inner.pending(row, false);
                        inner.set_status(None);
                    }
                    Err(error) => inner.set_status(Some(error)),
                }
            })
        };
        let weak = Rc::downgrade(self.inner);
        entry.connect_changed(move |entry| {
            if let Some(inner) = weak.upgrade().filter(|inner| inner.epoch.get() == epoch) {
                let changed = entry.text().as_str() != initial.borrow().as_str();
                inner.pending(row, changed);
                if !changed {
                    inner.set_status(None);
                }
            }
        });
        let action = commit.clone();
        entry.connect_activate(move |entry| action(entry));
        let focus = gtk::EventControllerFocus::new();
        let entry_ref = entry.downgrade();
        focus.connect_leave(move |_| {
            if let Some(entry) = entry_ref.upgrade() {
                commit(&entry);
            }
        });
        entry.add_controller(focus);
        self.attach(key, &entry);
    }

    fn toggle(
        &mut self,
        key: &'static str,
        value: Option<bool>,
        editable: bool,
        make_edit: impl Fn(bool) -> FieldEdit + 'static,
    ) {
        if value.is_none() {
            self.value(key, l10n::t("table_design.default_unknown"));
            return;
        }
        let button = gtk::CheckButton::new();
        button.set_active(value == Some(true));
        button.set_sensitive(editable);
        if editable {
            let epoch = self.inner.epoch.get();
            let weak = Rc::downgrade(self.inner);
            let id = self.id;
            let resetting = Cell::new(false);
            button.connect_toggled(move |button| {
                let Some(inner) = weak.upgrade().filter(|inner| inner.epoch.get() == epoch) else {
                    return;
                };
                if resetting.get() {
                    return;
                }
                if !inner.commit_pending() {
                    resetting.set(true);
                    button.set_active(!button.is_active());
                    resetting.set(false);
                    return;
                }
                match (inner.edit)(id, make_edit(button.is_active())) {
                    Ok(_) => inner.set_status(None),
                    Err(error) => {
                        resetting.set(true);
                        button.set_active(!button.is_active());
                        resetting.set(false);
                        inner.set_status(Some(error));
                    }
                }
            });
        }
        self.attach(key, &button);
    }

    fn options(
        &mut self,
        key: &'static str,
        items: Vec<(String, Option<FieldEdit>)>,
        selected: usize,
    ) {
        let strings: Vec<_> = items.iter().map(|(label, _)| label.as_str()).collect();
        let dropdown = gtk::DropDown::from_strings(&strings);
        dropdown.add_css_class("query-control");
        dropdown.set_selected(selected as u32);
        let weak = Rc::downgrade(self.inner);
        let epoch = self.inner.epoch.get();
        let id = self.id;
        let previous = Cell::new(dropdown.selected());
        let resetting = Cell::new(false);
        dropdown.connect_selected_notify(move |dropdown| {
            let Some(inner) = weak.upgrade().filter(|inner| inner.epoch.get() == epoch) else {
                return;
            };
            if resetting.get() {
                return;
            }
            let index = dropdown.selected();
            let Some(edit) = items.get(index as usize).and_then(|(_, edit)| edit.clone()) else {
                return;
            };
            if !inner.commit_pending() {
                resetting.set(true);
                dropdown.set_selected(previous.get());
                resetting.set(false);
                return;
            }
            match (inner.edit)(id, edit) {
                Ok(_) => {
                    previous.set(index);
                    inner.set_status(None);
                }
                Err(error) => {
                    resetting.set(true);
                    dropdown.set_selected(previous.get());
                    resetting.set(false);
                    inner.set_status(Some(error));
                }
            }
        });
        self.attach(key, &dropdown);
    }

    fn defaults(&mut self, view: &Presentation) {
        let current = &view.field.default;
        let kind = match current {
            FieldDefault::Absent => "table_design.default_absent",
            FieldDefault::Null => "table_design.default_null",
            FieldDefault::Constant(_) | FieldDefault::OriginalConstant(_) => {
                "table_design.default_constant"
            }
            FieldDefault::Expression(_) => "table_design.default_expression",
            FieldDefault::Native(_) => "table_design.default_native",
            FieldDefault::Unknown => "table_design.default_unknown",
        };
        if view.can_edit(Property::Default) {
            let constant = match current {
                FieldDefault::Constant(_) | FieldDefault::OriginalConstant(_) => None,
                _ => Some(FieldDefault::Constant(Literal::Text(String::new()))),
            };
            let mut items = vec![
                ("table_design.default_absent", Some(FieldDefault::Absent)),
                ("table_design.default_null", Some(FieldDefault::Null)),
                ("table_design.default_constant", constant),
            ];
            if view.can_edit(Property::DefaultExpression) {
                // An empty expression is an editable local state. It conveys
                // intent without proposing an engine expression on the user's behalf.
                let expression = match current {
                    FieldDefault::Expression(_) => None,
                    _ => Some(FieldDefault::Expression(String::new())),
                };
                items.push(("table_design.default_expression", expression));
            }
            if let Some(selected) = items.iter().position(|(key, _)| *key == kind) {
                self.options(
                    "table_design.field_default",
                    items
                        .into_iter()
                        .map(|(key, value)| {
                            (l10n::t(key).to_owned(), value.map(FieldEdit::Default))
                        })
                        .collect(),
                    selected,
                );
            } else {
                self.value("table_design.field_default", l10n::t(kind));
            }
        } else {
            self.value("table_design.field_default", l10n::t(kind));
        }

        let key = "table_design.default_value";
        match current {
            FieldDefault::Native(raw) => self.value(key, raw),
            FieldDefault::OriginalConstant(raw) => {
                self.value(key, raw);
                if view.can_edit(Property::Default) {
                    self.literal_kinds(None);
                }
            }
            FieldDefault::Constant(value) if view.can_edit(Property::Default) => {
                self.literal_kinds(Some(value));
                match value {
                    Literal::Text(_) => {
                        self.text(key, &value.input(), true, VALUE_MAX_CHARS, |value| {
                            Ok(FieldEdit::Default(FieldDefault::Constant(Literal::Text(
                                value,
                            ))))
                        })
                    }
                    Literal::Integer(_) => {
                        self.text(key, &value.input(), true, VALUE_MAX_CHARS, |value| {
                            value
                                .trim()
                                .parse::<i64>()
                                .map(|value| {
                                    FieldEdit::Default(FieldDefault::Constant(Literal::Integer(
                                        value,
                                    )))
                                })
                                .map_err(|_| DraftError::Invalid)
                        })
                    }
                    Literal::Decimal(_) => {
                        self.text(key, &value.input(), true, VALUE_MAX_CHARS, |value| {
                            Ok(FieldEdit::Default(FieldDefault::Constant(
                                Literal::Decimal(value.trim().to_owned()),
                            )))
                        })
                    }
                    Literal::Boolean(value) => {
                        self.options(
                            key,
                            [false, true]
                                .into_iter()
                                .map(|value| {
                                    let key = if value {
                                        "table_design.literal_true"
                                    } else {
                                        "table_design.literal_false"
                                    };
                                    (
                                        l10n::t(key).to_owned(),
                                        Some(FieldEdit::Default(FieldDefault::Constant(
                                            Literal::Boolean(value),
                                        ))),
                                    )
                                })
                                .collect(),
                            usize::from(*value),
                        );
                    }
                }
            }
            FieldDefault::Constant(value) => self.value(key, &value.input()),
            FieldDefault::Expression(raw) => self.text(
                key,
                raw,
                view.can_edit(Property::DefaultExpression),
                VALUE_MAX_CHARS,
                |value| Ok(FieldEdit::Default(FieldDefault::Expression(value))),
            ),
            FieldDefault::Unknown | FieldDefault::Absent | FieldDefault::Null => {}
        }
    }

    fn literal_kinds(&mut self, current: Option<&Literal>) {
        let mut items = vec![
            ("table_design.literal_text", Literal::Text(String::new())),
            ("table_design.literal_integer", Literal::Integer(0)),
            (
                "table_design.literal_decimal",
                Literal::Decimal("0.0".to_owned()),
            ),
            ("table_design.literal_boolean", Literal::Boolean(false)),
        ];
        if let Some(current) = current {
            let selected = items
                .iter()
                .position(|(_, value)| {
                    std::mem::discriminant(value) == std::mem::discriminant(current)
                })
                .unwrap_or(0);
            items[selected].1 = current.clone();
            self.options(
                "table_design.literal_kind",
                literal_options(items),
                selected,
            );
        } else {
            let mut options = vec![("—".to_owned(), None)];
            options.extend(literal_options(items));
            self.options("table_design.literal_kind", options, 0);
        }
    }
}

fn literal_options(items: Vec<(&'static str, Literal)>) -> Vec<(String, Option<FieldEdit>)> {
    items
        .into_iter()
        .map(|(key, value)| {
            (
                l10n::t(key).to_owned(),
                Some(FieldEdit::Default(FieldDefault::Constant(value))),
            )
        })
        .collect()
}
