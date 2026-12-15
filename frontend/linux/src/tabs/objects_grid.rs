//! Native Objects grid columns and the projection of stable object identities.

use super::{OBJECTS_KIND_COLUMN_WIDTH, ObjectsPage, ObjectsSelection, item_entry};
use crate::backend::metadata::NodeView;
use crate::backend::query::{CellStyle, CellView};
use crate::backend::table::TableEntry;
use crate::grid_style;
use crate::l10n;
use crate::layout::{self, Gap, Metrics, Tier, gap};
use crate::proto::services::v1::{ObjectListCapabilities, ObjectListMetadata, ObjectRef};
use gtk::{gdk, glib, prelude::*};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

pub(super) struct ObjectRow {
    pub(super) entry: TableEntry,
    pub(super) search_name: glib::GString,
    sort_name: glib::GString,
    metadata: Option<Box<ObjectListMetadata>>,
}

impl ObjectRow {
    pub(super) fn from_node(node: NodeView) -> Self {
        Self {
            search_name: glib::casefold(&node.reference.name),
            sort_name: glib::casefold(&node.display_name),
            entry: TableEntry {
                reference: node.reference,
                display_name: node.display_name,
                kind: node.kind,
            },
            metadata: node.list_metadata,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjectColumn {
    Number,
    Name,
    Kind,
    Rows,
    Size,
    Created,
    Modified,
    Comment,
}

impl ObjectColumn {
    fn title(self) -> &'static str {
        l10n::t(match self {
            Self::Number => "objects_page.header_row",
            Self::Name => "objects_page.header_name",
            Self::Kind => "objects_page.header_type",
            Self::Rows => "objects_page.column_rows",
            Self::Size => "objects_page.column_size",
            Self::Created => "objects_page.column_created",
            Self::Modified => "objects_page.column_modified",
            Self::Comment => "objects_page.column_comment",
        })
    }

    fn default_width(self, m: &Metrics) -> i32 {
        match self {
            Self::Number => m.table_grid_row_number_width,
            Self::Kind => OBJECTS_KIND_COLUMN_WIDTH,
            _ => m.column_width,
        }
    }

    fn cell(self, row: &ObjectRow) -> CellView {
        let unknown = || l10n::t("objects_page.value_unknown").to_owned();
        let value = row.metadata.as_ref();
        let (text, style) = match self {
            Self::Name => (row.entry.display_name.clone(), CellStyle::Normal),
            Self::Kind => (row.entry.kind_label().to_owned(), CellStyle::Normal),
            Self::Rows => (
                value
                    .and_then(|value| {
                        let count = value.row_count?.to_string();
                        Some(if value.row_count_exact {
                            count
                        } else {
                            l10n::tf("objects_page.value_estimated", &[("count", count)])
                        })
                    })
                    .unwrap_or_else(unknown),
                CellStyle::Number,
            ),
            Self::Size => (
                value
                    .and_then(|value| value.size_bytes)
                    .map(|size| {
                        l10n::tf(
                            "objects_page.value_size_bytes",
                            &[("bytes", size.to_string())],
                        )
                    })
                    .unwrap_or_else(unknown),
                CellStyle::Number,
            ),
            Self::Created => (
                value
                    .and_then(|value| value.created_at.clone())
                    .unwrap_or_else(unknown),
                CellStyle::Temporal,
            ),
            Self::Modified => (
                value
                    .and_then(|value| value.modified_at.clone())
                    .unwrap_or_else(unknown),
                CellStyle::Temporal,
            ),
            Self::Comment => (
                value
                    .and_then(|value| value.comment.clone())
                    .unwrap_or_else(unknown),
                CellStyle::Normal,
            ),
            Self::Number => unreachable!("row numbers come from the current view position"),
        };
        CellView {
            tooltip: text.clone(),
            text,
            style,
            truncated: false,
        }
    }

    fn label_factory(self) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                let label = grid_style::value_label();
                if self == Self::Kind {
                    label.add_css_class("dim-label");
                }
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
                grid_style::reset_value(&label);
                grid_style::bind_value(
                    &label,
                    &self.cell(&row.borrow::<ObjectRow>()),
                    false,
                    false,
                );
            }
        });
        factory
    }

    fn sorter(self) -> gtk::CustomSorter {
        gtk::CustomSorter::new(move |left, right| {
            let (Some(left), Some(right)) = (
                left.downcast_ref::<glib::BoxedAnyObject>(),
                right.downcast_ref::<glib::BoxedAnyObject>(),
            ) else {
                return gtk::Ordering::Equal;
            };
            let left = left.borrow::<ObjectRow>();
            let right = right.borrow::<ObjectRow>();
            let compare_name = || left.sort_name.cmp(&right.sort_name);
            let primary = if self == Self::Kind {
                left.entry.kind_label().cmp(right.entry.kind_label())
            } else {
                compare_name()
            };
            let left_ref = &left.entry.reference;
            let right_ref = &right.entry.reference;
            primary
                .then_with(compare_name)
                .then_with(|| left_ref.catalog.cmp(&right_ref.catalog))
                .then_with(|| left_ref.schema.cmp(&right_ref.schema))
                .then_with(|| left_ref.kind.cmp(&right_ref.kind))
                .then_with(|| left_ref.name.cmp(&right_ref.name))
                .into()
        })
    }
}

struct Column {
    kind: ObjectColumn,
    view: gtk::ColumnViewColumn,
    toggle: Option<gtk::CheckButton>,
    user_width: Cell<Option<(i32, Tier)>>,
}

pub(super) struct ObjectsColumns {
    pub(super) button: gtk::MenuButton,
    columns: Vec<Column>,
    applying_width: Cell<bool>,
}

impl ObjectsColumns {
    pub(super) fn new(
        grid: &gtk::ColumnView,
        number_factory: gtk::SignalListItemFactory,
        name_factory: gtk::SignalListItemFactory,
    ) -> Self {
        let label = l10n::t("objects_page.columns");
        let list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let panel = gtk::Popover::builder()
            .child(&list)
            .autohide(true)
            .position(gtk::PositionType::Bottom)
            .build();
        panel.add_css_class("table-tool-panel");
        panel.add_css_class("table-tool-more");
        panel.update_property(&[gtk::accessible::Property::Label(label)]);

        let icon = gtk::Image::from_icon_name(crate::icons::COLUMNS);
        icon.add_css_class("table-tool-glyph");
        let button = gtk::MenuButton::builder()
            .child(&icon)
            .popover(&panel)
            .valign(gtk::Align::Center)
            .tooltip_text(label)
            .visible(false)
            .build();
        button.add_css_class("query-control");
        button.add_css_class("objects-action-icon");
        button.update_property(&[gtk::accessible::Property::Label(label)]);

        let metrics = layout::metrics();
        let columns = [
            ObjectColumn::Number,
            ObjectColumn::Name,
            ObjectColumn::Kind,
            ObjectColumn::Rows,
            ObjectColumn::Size,
            ObjectColumn::Created,
            ObjectColumn::Modified,
            ObjectColumn::Comment,
        ]
        .into_iter()
        .map(|kind| {
            let factory = match kind {
                ObjectColumn::Number => number_factory.clone(),
                ObjectColumn::Name => name_factory.clone(),
                _ => kind.label_factory(),
            };
            let view = gtk::ColumnViewColumn::new(Some(kind.title()), Some(factory));
            view.set_resizable(kind != ObjectColumn::Number);
            view.set_fixed_width(if kind == ObjectColumn::Name {
                crate::data_page::column_width()
            } else {
                kind.default_width(&metrics)
            });
            view.set_expand(kind == ObjectColumn::Name);
            if matches!(kind, ObjectColumn::Name | ObjectColumn::Kind) {
                view.set_sorter(Some(&kind.sorter()));
            }
            let visible = matches!(
                kind,
                ObjectColumn::Number | ObjectColumn::Name | ObjectColumn::Kind
            );
            view.set_visible(visible);
            grid.append_column(&view);
            let toggle = if matches!(kind, ObjectColumn::Number | ObjectColumn::Name) {
                None
            } else {
                let check = gtk::CheckButton::with_label(kind.title());
                check.add_css_class("table-tool-check");
                check.set_active(visible);
                check.set_visible(visible);
                let column = view.downgrade();
                check.connect_toggled(move |check| {
                    if let Some(column) = column.upgrade() {
                        column.set_visible(check.is_visible() && check.is_active());
                    }
                });
                list.append(&check);
                Some(check)
            };
            Column {
                kind,
                view,
                toggle,
                user_width: Cell::new(None),
            }
        })
        .collect();
        grid.append_column(&grid_style::resize_sentinel());
        Self {
            button,
            columns,
            applying_width: Cell::new(false),
        }
    }

    pub(super) fn set_capabilities(&self, capabilities: &ObjectListCapabilities) {
        for column in &self.columns {
            let Some(toggle) = column.toggle.as_ref() else {
                continue;
            };
            let available = match column.kind {
                ObjectColumn::Rows | ObjectColumn::Size => capabilities.table_statistics,
                ObjectColumn::Created | ObjectColumn::Modified | ObjectColumn::Comment => {
                    capabilities.table_properties
                }
                _ => true,
            };
            toggle.set_visible(available);
            column.view.set_visible(available && toggle.is_active());
        }
    }

    pub(super) fn reapply_tier(&self, new: Tier) {
        let metrics = Metrics::for_tier(new);
        self.applying_width.set(true);
        for column in &self.columns {
            let width = column.user_width.get().map_or_else(
                || column.kind.default_width(&metrics),
                |saved| grid_style::manual_width_for_tier(saved, new),
            );
            column.view.set_fixed_width(width);
        }
        self.applying_width.set(false);
    }

    pub(super) fn install_resizing(&self, page: &Rc<ObjectsPage>) {
        for (index, column) in self.columns.iter().enumerate().skip(1) {
            let weak = Rc::downgrade(page);
            column.view.connect_fixed_width_notify(move |view| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                let width = view.fixed_width();
                if page.columns.applying_width.get() {
                    return;
                }
                if width >= 0 {
                    let column = &page.columns.columns[index];
                    column.user_width.set(Some((width, layout::current_tier())));
                    if crate::qa::enabled() {
                        eprintln!("[objects.width] user {}", column.kind.title());
                    }
                    return;
                }
                // GTK sets -1 for a header separator double-click. Measure the
                // currently loaded inventory once native handling has completed.
                let weak = Rc::downgrade(&page);
                let generation = page.generation.get();
                glib::idle_add_local_once(move || {
                    if let Some(page) = weak.upgrade()
                        && page.generation.get() == generation
                        && page.columns.columns[index].view.fixed_width() == -1
                    {
                        let width = page.columns.fitted_width(&page, index);
                        let column = &page.columns.columns[index];
                        column.user_width.set(Some((width, layout::current_tier())));
                        page.columns.applying_width.set(true);
                        column.view.set_fixed_width(width);
                        page.columns.applying_width.set(false);
                        if crate::qa::enabled() {
                            eprintln!("[objects.width] fit {}", column.kind.title());
                        }
                    }
                });
            });
        }
    }

    fn fitted_width(&self, page: &ObjectsPage, index: usize) -> i32 {
        let kind = self.columns[index].kind;
        let metrics = layout::metrics();
        let icon = if kind == ObjectColumn::Name {
            metrics.icon_box + gap(Gap::Md)
        } else {
            0
        };
        let measure = grid_style::ColumnMeasure::new(&page.grid, metrics);
        let mut widest = measure.header(kind.title());
        for position in 0..page.store.n_items() {
            if widest >= measure.limit() {
                break;
            }
            if let Some(row) = page
                .store
                .item(position)
                .and_downcast::<glib::BoxedAnyObject>()
            {
                widest = widest.max(measure.cell(&kind.cell(&row.borrow::<ObjectRow>())) + icon);
            }
        }
        measure.fit(widest)
    }
}

impl ObjectsPage {
    pub(super) fn install_grid_input(self: &Rc<Self>) {
        for column in &self.columns.columns {
            let Some(factory) = column
                .view
                .factory()
                .and_downcast::<gtk::SignalListItemFactory>()
            else {
                continue;
            };
            let weak = Rc::downgrade(self);
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(cell) = item.child() else {
                    return;
                };
                let click = gtk::GestureClick::new();
                click.set_button(0);
                click.set_propagation_phase(gtk::PropagationPhase::Capture);
                let weak = weak.clone();
                let item = item.downgrade();
                click.connect_pressed(move |gesture, clicks, x, y| {
                    let (Some(page), Some(item)) = (weak.upgrade(), item.upgrade()) else {
                        return;
                    };
                    if item_entry(&item).is_none() {
                        return;
                    }
                    let position = item.position();
                    match gesture.current_button() {
                        gdk::BUTTON_PRIMARY => {
                            gesture.set_state(gtk::EventSequenceState::Claimed);
                            let modifiers = gesture.current_event_state();
                            if clicks == 2 {
                                if page.selection.is_selected(position)
                                    && !modifiers.intersects(
                                        gdk::ModifierType::CONTROL_MASK
                                            | gdk::ModifierType::SHIFT_MASK,
                                    )
                                {
                                    page.grid.emit_by_name::<()>("activate", &[&position]);
                                }
                            } else {
                                if let Some(cell) = gesture.widget() {
                                    page.focus_bound_row(&cell, position);
                                }
                                page.select_row(position, modifiers);
                            }
                        }
                        gdk::BUTTON_SECONDARY => {
                            let Some(point) = gesture.widget().and_then(|cell| {
                                cell.compute_point(
                                    &page.grid,
                                    &gtk::graphene::Point::new(x as f32, y as f32),
                                )
                            }) else {
                                return;
                            };
                            gesture.set_state(gtk::EventSequenceState::Claimed);
                            if !page.selection.is_selected(position) {
                                page.select_row(position, gdk::ModifierType::empty());
                            }
                            page.open_row_menu(point);
                        }
                        _ => {}
                    }
                });
                cell.add_controller(click);
            });
        }

        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        key.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(page) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter
                    if modifiers.is_empty() && !page.focus_in_header() =>
                {
                    if let Some(command) = page
                        .single_selected()
                        .and_then(|entry| Self::activation_command(entry.kind))
                    {
                        page.run_command(command);
                    }
                }
                gdk::Key::Escape => {
                    page.anchor.take();
                    page.change_selection(false, || page.selection.unselect_all());
                }
                gdk::Key::a if modifiers.contains(gdk::ModifierType::CONTROL_MASK) => {
                    page.change_selection(false, || page.selection.select_all());
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.grid.add_controller(key);

        let weak = Rc::downgrade(self);
        self.selection.connect_selection_changed(move |_, _, _| {
            if let Some(page) = weak.upgrade()
                && !page.applying_projection.get()
            {
                let anchor = page.single_selected().map(|entry| entry.reference);
                page.anchor.replace(anchor);
                page.publish_selection(true);
            }
        });

        let weak = Rc::downgrade(self);
        self.grid.connect_activate(move |_, position| {
            if let Some(page) = weak.upgrade()
                && let Some(selected) = page.single_selected()
                && page
                    .entry_at(position)
                    .is_some_and(|entry| entry.reference == selected.reference)
                && let Some(command) = Self::activation_command(selected.kind)
            {
                page.run_command(command);
            }
        });
    }

    pub(super) fn install_sort(self: &Rc<Self>) {
        let Some(sorter) = self.grid.sorter() else {
            return;
        };
        // Bracket the native sorter/model update. Intermediate GtkMultiSelection
        // notifications are positional and must never trigger Inspector reads.
        let weak = Rc::downgrade(self);
        sorter.connect_changed(move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.applying_projection.set(true);
            }
        });
        self.visible_rows.set_sorter(Some(&sorter));
        let weak = Rc::downgrade(self);
        sorter.connect_changed(move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.finish_projection();
            }
        });
    }

    fn focus_in_header(&self) -> bool {
        self.grid
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|widget| {
                widget.css_name() == "header"
                    || widget
                        .parent()
                        .is_some_and(|parent| parent.css_name() == "header")
            })
    }

    fn focus_bound_row(&self, cell: &gtk::Widget, position: u32) {
        let mut parent = cell.parent();
        while let Some(widget) = parent {
            if widget.css_name() == "row" && widget.grab_focus() {
                return;
            }
            if widget == self.grid {
                break;
            }
            parent = widget.parent();
        }
        self.focus_row(position);
    }

    pub(super) fn focus_row(&self, position: u32) {
        self.grid.grab_focus();
        self.grid.scroll_to(
            position.min(self.visible_rows.n_items().saturating_sub(1)),
            None,
            gtk::ListScrollFlags::FOCUS,
            None,
        );
    }

    pub(super) fn select_row(&self, position: u32, modifiers: gdk::ModifierType) {
        let Some(entry) = self.entry_at(position) else {
            return;
        };
        if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            let anchor = self.anchor.borrow().as_ref().and_then(|anchor| {
                (0..self.visible_rows.n_items()).find(|index| {
                    self.entry_at(*index)
                        .is_some_and(|row| &row.reference == anchor)
                })
            });
            let start = anchor.unwrap_or(position);
            if anchor.is_none() {
                self.anchor.replace(Some(entry.reference));
            }
            self.change_selection(false, || {
                self.selection
                    .select_range(start.min(position), start.abs_diff(position) + 1, true)
            });
        } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
            self.anchor.replace(Some(entry.reference));
            self.change_selection(false, || {
                if self.selection.is_selected(position) {
                    self.selection.unselect_item(position)
                } else {
                    self.selection.select_item(position, false)
                }
            });
        } else {
            self.anchor.replace(Some(entry.reference));
            self.change_selection(true, || self.selection.select_item(position, true));
        }
    }

    pub(super) fn update_projection(&self, mutate: impl FnOnce()) {
        self.applying_projection.set(true);
        mutate();
        self.finish_projection();
    }

    fn finish_projection(&self) {
        let selected = gtk::Bitset::new_empty();
        let size = self.visible_rows.n_items();
        let anchor_visible = {
            let identities = self.selected_refs.borrow();
            let anchor = self.anchor.borrow();
            let mut anchor_visible = false;
            if !identities.is_empty() || anchor.is_some() {
                for position in 0..size {
                    if let Some(entry) = self.entry_at(position) {
                        if identities.contains(&entry.reference) {
                            selected.add(position);
                        }
                        anchor_visible |= anchor.as_ref() == Some(&entry.reference);
                    }
                }
            }
            anchor_visible
        };
        if !anchor_visible {
            self.anchor.take();
        }
        self.selection
            .set_selection(&selected, &gtk::Bitset::new_range(0, size));
        self.applying_projection.set(false);
        self.close_row_menu();
        self.publish_selection(false);
    }

    fn change_selection(&self, user_initiated: bool, select: impl FnOnce() -> bool) {
        self.applying_projection.set(true);
        select();
        self.applying_projection.set(false);
        self.publish_selection(user_initiated);
    }

    fn publish_selection(&self, user_initiated: bool) {
        let identities = self.selected_objects().into_iter().collect::<HashSet<_>>();
        if self.selected_refs.borrow().eq(&identities) {
            if !user_initiated || identities.len() != 1 {
                return;
            }
        } else {
            self.selected_refs.replace(identities);
            self.update_toolbar();
        }
        self.close_row_menu();
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select(self.selection_state(user_initiated));
        }
    }

    pub(super) fn single_selected(&self) -> Option<TableEntry> {
        let selected = self.selection.selection();
        (selected.size() == 1)
            .then(|| self.entry_at(selected.minimum()))
            .flatten()
    }

    pub(super) fn selected_objects(&self) -> Vec<ObjectRef> {
        let selection = self.selection.selection();
        gtk::BitsetIter::init_first(&selection)
            .into_iter()
            .flat_map(|(rest, first)| std::iter::once(first).chain(rest))
            .filter_map(|position| self.entry_at(position).map(|entry| entry.reference))
            .collect()
    }

    pub(super) fn selection_state(&self, user_initiated: bool) -> ObjectsSelection {
        if let Some(entry) = self.single_selected() {
            return ObjectsSelection::Single {
                entry,
                user_initiated,
            };
        }
        match self.selected_refs.borrow().len() {
            0 => ObjectsSelection::None,
            count => ObjectsSelection::Multiple(count),
        }
    }

    pub(super) fn close_row_menu(&self) {
        self.action_revision
            .set(self.action_revision.get().wrapping_add(1));
        if let Some(menu) = self.menu.take() {
            menu.popdown();
        }
    }
}
