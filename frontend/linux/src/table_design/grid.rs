//! Virtualized projection of a draft's stable field IDs into native GTK columns.

use std::cell::Cell;
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};

use super::draft::{Draft, FieldId};
use crate::grid_style;
use crate::l10n;
use crate::layout::Metrics;

const NAME: usize = 1;
const TITLES: [&str; 7] = [
    "table_design.field_index",
    "table_design.field_name",
    "table_design.field_type",
    "table_design.field_pk",
    "table_design.field_not_null",
    "table_design.field_identity",
    "table_design.field_default",
];

#[derive(PartialEq, Eq)]
struct Row {
    id: FieldId,
    can_edit_name: bool,
    cells: [String; TITLES.len()],
}

type Rename = Rc<dyn Fn(FieldId, String) -> bool>;
type Pending = Rc<dyn Fn(bool)>;

pub(super) struct FieldGrid {
    model: gio::ListStore,
    selection: gtk::SingleSelection,
    view: gtk::ColumnView,
    columns: Vec<gtk::ColumnViewColumn>,
    replacing: Rc<Cell<bool>>,
    active_name: Rc<glib::WeakRef<gtk::EditableLabel>>,
}

impl FieldGrid {
    pub(super) fn new(
        rename: impl Fn(FieldId, String) -> bool + 'static,
        pending: impl Fn(bool) + 'static,
    ) -> Self {
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(model.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        let view = grid_style::view(selection.clone());
        view.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "table_design.field_grid",
        ))]);

        let replacing = Rc::new(Cell::new(false));
        let active_name = Rc::new(glib::WeakRef::new());
        let rename: Rename = Rc::new(rename);
        let pending: Pending = Rc::new(pending);
        let columns = TITLES
            .iter()
            .enumerate()
            .map(|(index, title)| {
                let factory = if index == NAME {
                    name_factory(&selection, &rename, &pending, &replacing, &active_name)
                } else {
                    value_factory(index)
                };
                let column = gtk::ColumnViewColumn::new(Some(l10n::t(title)), Some(factory));
                column.set_resizable(index != 0);
                column.set_expand(index == TITLES.len() - 1);
                view.append_column(&column);
                column
            })
            .collect();
        view.append_column(&grid_style::resize_sentinel());

        Self {
            model,
            selection,
            view,
            columns,
            replacing,
            active_name,
        }
    }

    pub(super) fn view(&self) -> &gtk::ColumnView {
        &self.view
    }

    pub(super) fn apply_metrics(&self, metrics: &Metrics) {
        for (index, column) in self.columns.iter().enumerate() {
            column.set_fixed_width(match index {
                0 => metrics.table_grid_row_number_width,
                NAME | 2 | 6 => metrics.column_width,
                _ => metrics.table_grid_column_min,
            });
        }
    }

    pub(super) fn connect_selected(&self, changed: impl Fn() + 'static) {
        let replacing = self.replacing.clone();
        self.selection.connect_selected_notify(move |_| {
            if !replacing.get() {
                changed();
            }
        });
    }

    pub(super) fn selected(&self) -> Option<FieldId> {
        self.selection
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|row| row.borrow::<Row>().id)
    }

    pub(super) fn sync(&self, draft: Option<&Draft>, selected: Option<FieldId>, editable: bool) {
        let rows: Vec<_> = draft
            .into_iter()
            .flat_map(|draft| {
                draft
                    .fields()
                    .iter()
                    .enumerate()
                    .map(move |(index, field)| Row {
                        id: field.id,
                        can_edit_name: editable && draft.can_edit_name(field.id),
                        cells: [
                            (index + 1).to_string(),
                            field.name.clone(),
                            field.declared_type.clone(),
                            field.primary_key.map_or_else(
                                || l10n::t("table_design.no").to_owned(),
                                |rank| rank.to_string(),
                            ),
                            boolean(field.nullable.map(|value| !value)),
                            boolean(field.identity),
                            field.default.display(),
                        ],
                    })
            })
            .collect();
        let old_count = self.model.n_items() as usize;
        let matches = |old: usize, new: usize| {
            self.model
                .item(old as u32)
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|item| *item.borrow::<Row>() == rows[new])
        };
        let common = old_count.min(rows.len());
        let prefix = (0..common)
            .take_while(|&index| matches(index, index))
            .count();
        let suffix = (1..=common - prefix)
            .take_while(|&offset| matches(old_count - offset, rows.len() - offset))
            .count();
        let new_count = rows.len();
        let selected = selected.and_then(|id| rows.iter().position(|row| row.id == id));
        if prefix != old_count || prefix != new_count {
            let changed: Vec<_> = rows
                .into_iter()
                .skip(prefix)
                .take(new_count - prefix - suffix)
                .map(glib::BoxedAnyObject::new)
                .collect();
            self.replacing.set(true);
            self.model.splice(
                prefix as u32,
                (old_count - prefix - suffix) as u32,
                &changed,
            );
        }
        self.selection
            .set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32));
        self.replacing.set(false);
    }

    pub(super) fn reveal(&self, id: FieldId) {
        let position = self.selection.selected();
        if self.selected() == Some(id) {
            self.view
                .scroll_to(position, None, gtk::ListScrollFlags::NONE, None);
        }
    }

    pub(super) fn commit_inline(&self) {
        if let Some(editor) = self.active_name.upgrade()
            && editor.is_editing()
        {
            editor.stop_editing(true);
        }
    }
}

fn boolean(value: Option<bool>) -> String {
    l10n::t(match value {
        Some(true) => "table_design.yes",
        Some(false) => "table_design.no",
        None => "table_design.unknown",
    })
    .to_owned()
}

fn name_factory(
    selection: &gtk::SingleSelection,
    rename: &Rename,
    pending: &Pending,
    replacing: &Rc<Cell<bool>>,
    active_name: &Rc<glib::WeakRef<gtk::EditableLabel>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let selection = selection.downgrade();
    let replacing_on_unbind = replacing.clone();
    let (rename, pending, replacing) = (rename.clone(), pending.clone(), replacing.clone());
    let active_name = active_name.clone();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let label = gtk::EditableLabel::new("");
        label.add_css_class("sqarvo-cell");
        label.set_alignment(0.0);
        label.set_width_chars(1);
        label.update_property(&[gtk::accessible::Property::Description(l10n::t(
            TITLES[NAME],
        ))]);
        // EditableLabel handles presses itself, including when its editor is disabled.
        // Select the field so a protected name still opens the rest of its properties.
        let select_row = gtk::GestureClick::new();
        select_row.set_button(gdk::BUTTON_PRIMARY);
        select_row.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (select_item, select_model) = (item.downgrade(), selection.clone());
        select_row.connect_pressed(move |_, _, _, _| {
            if let (Some(item), Some(model)) = (select_item.upgrade(), select_model.upgrade()) {
                model.set_selected(item.position());
            }
        });
        label.add_controller(select_row);
        let (item_ref, selection, rename, pending, replacing) = (
            item.downgrade(),
            selection.clone(),
            rename.clone(),
            pending.clone(),
            replacing.clone(),
        );
        let active_name = active_name.clone();
        let changed_pending = pending.clone();
        label.connect_changed(move |label| {
            if label.is_editing() {
                changed_pending(true);
            }
        });
        label.connect_editing_notify(move |label| {
            let Some(item) = item_ref.upgrade() else {
                return;
            };
            if label.is_editing() {
                active_name.set(Some(label));
                if let Some(selection) = selection.upgrade() {
                    selection.set_selected(item.position());
                }
                return;
            }
            if !replacing.get()
                && let Some(row) = item.item().and_downcast::<glib::BoxedAnyObject>()
            {
                let row = row.borrow::<Row>();
                let text = label.text();
                if text.as_str() != row.cells[NAME] && !rename(row.id, text.to_string()) {
                    label.set_text(&row.cells[NAME]);
                }
            }
            if active_name.upgrade().as_ref() == Some(label) {
                active_name.set(None);
                pending(false);
            }
        });
        item.set_child(Some(&label));
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(label), Some(row)) = (
            item.child().and_downcast::<gtk::EditableLabel>(),
            item.item().and_downcast::<glib::BoxedAnyObject>(),
        ) {
            let row = row.borrow::<Row>();
            label.set_editable(row.can_edit_name);
            label.set_text(&row.cells[NAME]);
            label.update_property(&[gtk::accessible::Property::Label(&row.cells[NAME])]);
            label.set_tooltip_text(Some(if row.can_edit_name {
                l10n::t("table_design.inline_name")
            } else {
                &row.cells[NAME]
            }));
        }
    });
    factory.connect_unbind(move |_, item| {
        if let Some(label) = item
            .downcast_ref::<gtk::ListItem>()
            .and_then(|item| item.child().and_downcast::<gtk::EditableLabel>())
            && label.is_editing()
        {
            label.stop_editing(!replacing_on_unbind.get());
        }
    });
    factory
}

fn value_factory(index: usize) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let label = if index == 0 {
                grid_style::number_label()
            } else {
                grid_style::value_label()
            };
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
            let row = row.borrow::<Row>();
            let value = &row.cells[index];
            label.set_text(value);
            label.set_tooltip_text(Some(value));
        }
    });
    factory
}
