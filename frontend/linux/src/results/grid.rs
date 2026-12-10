//! Interaction adapter for the virtualized query grid and its single-row view.

use super::ResultsView;
use crate::context_menu::{ContextMenu, Entry};
use crate::data_page::editing::{FullEditor, FullValue};
use crate::data_page::selection::{GridSelection, GridTarget, SelectionMode, scroll_drag_edge};
use crate::grid_style;
use crate::l10n;
use crate::proto::common::v1::ValueKind;
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

mod clipboard;
mod inline;

type EditBlockReason = Rc<dyn Fn() -> Option<String>>;

pub(super) struct Interaction {
    pub(super) mixed: RefCell<GridSelection>,
    native_sync: Cell<bool>,
    press: Cell<Option<Press>>,
    press_sequence: Cell<u64>,
    last_click: Cell<Option<Click>>,
    menu: RefCell<Option<Rc<ContextMenu>>>,
    full_editor: RefCell<Option<FullEdit>>,
    inline_editor: RefCell<Option<inline::Edit>>,
    paste_read: RefCell<Option<glib::JoinHandle<()>>>,
    paste_preview: glib::WeakRef<gtk::Window>,
    on_apply: RefCell<Option<Rc<dyn Fn()>>>,
    on_edit_blocked: RefCell<Option<EditBlockReason>>,
    view: gtk::Stack,
    detail_store: gio::ListStore,
    detail_view: gtk::ColumnView,
    pub(super) detail_active: Cell<bool>,
}

#[derive(Clone, Copy)]
struct Press {
    id: u64,
    target: GridTarget,
    origin: (f64, f64),
    pointer: (f64, f64),
    dragging: bool,
    click: Option<Click>,
}

#[derive(Clone, Copy)]
struct Click {
    target: GridTarget,
    position: (f64, f64),
    time: u32,
}

impl Click {
    fn follows(self, previous: Self, settings: &gtk::Settings) -> bool {
        let timeout = settings.gtk_double_click_time() as u32;
        let distance = f64::from(settings.gtk_double_click_distance());
        self.target == previous.target
            && self.time.wrapping_sub(previous.time) <= timeout
            && (self.position.0 - previous.position.0).abs() <= distance
            && (self.position.1 - previous.position.1).abs() <= distance
    }
}

struct FullEdit {
    target: GridTarget,
    popover: gtk::Popover,
}

impl FullEdit {
    fn detach(self) {
        self.popover.popdown();
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

struct DetailField {
    name: String,
    target: GridTarget,
}

impl Interaction {
    pub(super) fn new(scroll: &gtk::ScrolledWindow) -> Self {
        let view = gtk::Stack::builder()
            .vexpand(true)
            .vhomogeneous(false)
            .build();
        view.add_named(&grid_style::frame(scroll), Some("rows"));
        let detail_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let detail_view = grid_style::view(gtk::NoSelection::new(Some(detail_store.clone())));
        detail_view.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.detail_grid_name",
        ))]);
        let detail_scroll = grid_style::viewport(&detail_view);
        view.add_named(&grid_style::frame(&detail_scroll), Some("fields"));
        Self {
            mixed: RefCell::default(),
            native_sync: Cell::new(false),
            press: Cell::new(None),
            press_sequence: Cell::new(0),
            last_click: Cell::new(None),
            menu: RefCell::new(None),
            full_editor: RefCell::new(None),
            inline_editor: RefCell::new(None),
            paste_read: RefCell::new(None),
            paste_preview: glib::WeakRef::new(),
            on_apply: RefCell::new(None),
            on_edit_blocked: RefCell::new(None),
            view,
            detail_store,
            detail_view,
            detail_active: Cell::new(false),
        }
    }

    pub(super) fn widget(&self) -> &gtk::Stack {
        &self.view
    }

    pub(super) fn reset_detail(&self) {
        self.view.set_visible_child_name("rows");
        self.detail_store.remove_all();
    }

    pub(super) fn owns_input(&self) -> bool {
        self.full_editor.borrow().is_some()
            || self.inline_editor.borrow().is_some()
            || self.paste_preview.upgrade().is_some()
            || self.menu.borrow().is_some()
    }

    fn close_menu(&self) {
        if let Some(menu) = self.menu.take() {
            menu.popdown();
        }
    }
}

impl ResultsView {
    pub(super) fn connect_grid_interaction(self: &Rc<Self>) {
        self.install_detail_columns();
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        self.grid.add_controller(click.clone());
        self.grid.add_controller(drag.clone());
        click.group_with(&drag);

        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            let Some(event) = gesture.current_event().filter(|event| {
                event.surface() == view.grid.native().and_then(|native| native.surface())
            }) else {
                return;
            };
            if view.inline_owns_click(x, y) {
                return;
            }
            view.interaction.press.set(None);
            let Some((target, widget)) = view.grid_hit(x, y) else {
                view.interaction.last_click.set(None);
                return;
            };
            view.dismiss_full_editor();
            if !view.finish_inline_click(&widget) {
                view.interaction.last_click.set(None);
                gesture.set_state(gtk::EventSequenceState::Claimed);
                return;
            }
            let (target, widget) = view.grid_hit(x, y).unwrap_or((target, widget));
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let mods = gesture.current_event_state() & gtk::accelerator_get_default_mod_mask();
            let click = event
                .position()
                .filter(|_| mods.is_empty())
                .map(|position| Click {
                    target,
                    position,
                    time: event.time(),
                });
            view.focus_grid_row(&widget);
            view.interaction.mixed.borrow_mut().select(target, mods);
            let id = view.interaction.press_sequence.get() + 1;
            view.interaction.press_sequence.set(id);
            view.interaction.press.set(Some(Press {
                id,
                target,
                origin: (x, y),
                pointer: (x, y),
                dragging: false,
                click,
            }));
            view.publish_selection();
        });
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            let previous = view.interaction.last_click.take();
            let Some(click) = view
                .interaction
                .press
                .take()
                .filter(|press| !press.dragging)
                .and_then(|press| press.click)
            else {
                return;
            };
            let Some((target, widget)) =
                view.grid_hit(x, y).filter(|(hit, _)| *hit == click.target)
            else {
                return;
            };
            // A popover focus transition can restart GTK's click counter.
            // Compare completed grid clicks using the platform's thresholds.
            if previous.is_some_and(|previous| click.follows(previous, &view.grid.settings())) {
                view.start_grid_editor(target, &widget);
            } else {
                view.interaction.last_click.set(Some(click));
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, dx, dy| {
            if let Some(view) = weak.upgrade() {
                view.update_grid_drag(dx, dy);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, dx, dy| {
            if let Some(view) = weak.upgrade() {
                view.update_grid_drag(dx, dy);
                if view
                    .interaction
                    .press
                    .get()
                    .is_some_and(|press| press.dragging)
                {
                    view.interaction.press.set(None);
                    view.interaction.last_click.set(None);
                }
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.interaction.press.set(None);
                view.interaction.last_click.set(None);
            }
        });

        let menu = gtk::GestureClick::new();
        menu.set_button(gdk::BUTTON_SECONDARY);
        menu.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        menu.connect_pressed(move |gesture, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            if let Some((target, widget)) = view.grid_hit(x, y) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if !view.interaction.mixed.borrow().selected(target) {
                    view.interaction
                        .mixed
                        .borrow_mut()
                        .select(target, gdk::ModifierType::empty());
                    view.publish_selection();
                }
                view.focus_grid_row(&widget);
                view.interaction.last_click.set(None);
                view.open_context_menu(x, y);
            }
        });
        self.grid.add_controller(menu);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            if weak.upgrade().is_some_and(|view| view.grid_key(key, mods)) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.grid.add_controller(keys);

        let weak = Rc::downgrade(self);
        self.grid.connect_unmap(move |_| {
            if let Some(view) = weak.upgrade() {
                view.interaction.press.set(None);
                view.interaction.last_click.set(None);
                view.interaction.close_menu();
                view.abort_paste();
            }
        });

        let weak = Rc::downgrade(self);
        self.interaction.view.connect_map(move |_| {
            if let Some(view) = weak.upgrade()
                && let Some(editor) = view.interaction.full_editor.borrow().as_ref()
            {
                editor.popover.popup();
            }
        });

        let weak = Rc::downgrade(self);
        self.selection
            .connect_selection_changed(move |model, _, _| {
                if let Some(view) = weak.upgrade()
                    && !view.interaction.native_sync.get()
                {
                    // Native AT-SPI selection and native row activation share the Rows mode.
                    view.interaction
                        .mixed
                        .borrow_mut()
                        .import_native_rows(&model.selection());
                    view.publish_selection();
                }
            });
    }

    fn grid_hit(&self, x: f64, y: f64) -> Option<(GridTarget, gtk::Widget)> {
        self.interaction.mixed.borrow().hit(&self.grid, x, y)
    }

    fn update_grid_drag(self: &Rc<Self>, dx: f64, dy: f64) {
        let Some(mut press) = self.interaction.press.get() else {
            return;
        };
        let (x, y) = press.origin;
        press.pointer = (x + dx, y + dy);
        if !press.dragging
            && !self.grid.drag_check_threshold(
                x as i32,
                y as i32,
                press.pointer.0 as i32,
                press.pointer.1 as i32,
            )
        {
            return;
        }
        let start = !press.dragging;
        press.dragging = true;
        self.interaction.press.set(Some(press));
        self.extend_grid_drag(press, press.pointer);
        if start {
            let weak = Rc::downgrade(self);
            let last_time = Cell::new(None);
            self.grid.add_tick_callback(move |_, clock| {
                let Some(view) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let time = clock.frame_time();
                let seconds = last_time.replace(Some(time)).map_or(0.0, |last| {
                    ((time - last) as f64 / 1_000_000.0).clamp(0.0, 0.05)
                });
                view.grid_drag_tick(press.id, seconds)
            });
        }
    }

    fn extend_grid_drag(&self, press: Press, (x, y): (f64, f64)) {
        let Some((target, _)) = self.grid_hit(x, y) else {
            return;
        };
        let changed = self
            .interaction
            .mixed
            .borrow_mut()
            .select_range(press.target, target);
        if changed {
            self.publish_selection();
        }
    }

    fn grid_drag_tick(&self, id: u64, seconds: f64) -> glib::ControlFlow {
        let Some(press) = self.interaction.press.get().filter(|press| press.id == id) else {
            return glib::ControlFlow::Break;
        };
        let header = self
            .grid
            .first_child()
            .filter(|child| child.css_name() == "header")
            .map_or(0.0, |child| f64::from(child.height()));
        let (left, top) = (1.0, header + 2.0);
        let (right, bottom) = (
            f64::from(self.grid.width()) - 2.0,
            f64::from(self.grid.height()) - 2.0,
        );
        if right <= left || bottom <= top {
            return glib::ControlFlow::Continue;
        }
        let row_drag = self
            .interaction
            .mixed
            .borrow()
            .resolve(press.target)
            .is_some_and(|(_, field)| field.is_none());
        let (x, y) = press.pointer;
        if !row_drag && let Some(adjustment) = self.grid.hadjustment() {
            scroll_drag_edge(&adjustment, x, left, right, seconds);
        }
        if let Some(adjustment) = self.grid.vadjustment() {
            scroll_drag_edge(&adjustment, y, top, bottom, seconds);
        }
        self.extend_grid_drag(
            press,
            (
                if row_drag {
                    press.origin.0
                } else {
                    x.clamp(left, right)
                },
                y.clamp(top, bottom),
            ),
        );
        glib::ControlFlow::Continue
    }

    fn focus_grid_row(&self, widget: &gtk::Widget) {
        let mut parent = widget.parent();
        while let Some(widget) = parent {
            if widget.css_name() == "row" && widget.grab_focus() {
                return;
            }
            parent = widget.parent();
        }
        self.grid.grab_focus();
    }

    pub(crate) fn grid_will_handle_escape(&self) -> bool {
        let focused = self.grid.root().and_then(|root| root.focus());
        focused.is_some_and(|widget| widget == self.grid || widget.is_ancestor(&self.grid))
            && self.selection_summary().0 != SelectionMode::None
    }

    pub(super) fn has_grid_command_target(&self) -> bool {
        let focus = self.grid.root().and_then(|root| root.focus());
        !focus.is_some_and(|widget| {
            widget.css_name() == "header"
                || widget
                    .parent()
                    .is_some_and(|parent| parent.css_name() == "header")
        }) && self.interaction.mixed.borrow().focused().is_some()
    }

    fn grid_key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let mods = mods & gtk::accelerator_get_default_mod_mask();
        if let Some(handled) = self.inline_key(key, mods) {
            return handled;
        }
        if mods == gdk::ModifierType::CONTROL_MASK {
            match key {
                gdk::Key::c | gdk::Key::C => {
                    self.report_grid_result(self.copy_grid(false));
                    return true;
                }
                gdk::Key::v | gdk::Key::V => {
                    self.report_grid_result(self.start_paste());
                    return true;
                }
                gdk::Key::z | gdk::Key::Z => {
                    self.undo_local();
                    return true;
                }
                gdk::Key::s | gdk::Key::S => {
                    if let Some(action) = self.interaction.on_apply.borrow().clone() {
                        action();
                    }
                    return true;
                }
                _ => {}
            }
        }
        if mods.is_empty()
            && matches!(key, gdk::Key::F2 | gdk::Key::Return | gdk::Key::KP_Enter)
            && let Some((target, widget)) = self.focused_cell()
        {
            self.start_grid_editor(target, &widget);
            return true;
        }
        if (key == gdk::Key::Menu && mods.is_empty()
            || key == gdk::Key::F10 && mods == gdk::ModifierType::SHIFT_MASK)
            && let Some(target) = self.interaction.mixed.borrow().focused()
            && let Some(widget) = self.interaction.mixed.borrow().widget_for_target(target)
            && let Some(bounds) = widget.compute_bounds(&self.grid)
        {
            self.open_context_menu(bounds.x() as f64, bounds.y() as f64);
            return true;
        }
        let result = self.interaction.mixed.borrow_mut().navigate(key, mods);
        let Ok(scroll) = result else { return false };
        self.publish_selection();
        if let Some((row, field)) = scroll {
            self.scroll_to_target(row, field);
        }
        true
    }

    fn scroll_to_target(&self, row: u32, field: Option<usize>) {
        let index = field.map_or(0, |field| field + 1);
        let column = self.columns.borrow().get(index).cloned();
        self.grid
            .scroll_to(row, column.as_ref(), gtk::ListScrollFlags::NONE, None);
    }

    fn focused_cell(&self) -> Option<(GridTarget, gtk::Widget)> {
        let mixed = self.interaction.mixed.borrow();
        if mixed.summary() != (SelectionMode::Cells, 1) {
            return None;
        }
        let target = mixed.focused()?;
        Some((target, mixed.widget_for_target(target)?))
    }

    pub(super) fn publish_visible_fields(&self) {
        let fields = self
            .columns
            .borrow()
            .iter()
            .skip(1)
            .take(self.column_views.borrow().len())
            .enumerate()
            .filter_map(|(index, column)| column.is_visible().then_some(index))
            .collect();
        self.interaction
            .mixed
            .borrow_mut()
            .set_visible_fields(fields);
        self.publish_selection();
    }

    pub(super) fn publish_selection(&self) {
        self.interaction.mixed.borrow_mut().publish();
        self.interaction.close_menu();
        self.abort_paste();
        self.sync_native_rows();
        self.refresh_detail();
        self.notify_state_changed();
    }

    pub(super) fn with_native_selection_blocked(&self, mutate: impl FnOnce()) {
        let previous = self.interaction.native_sync.replace(true);
        mutate();
        self.interaction.native_sync.set(previous);
    }

    pub(super) fn sync_native_rows(&self) {
        let selected = self.interaction.mixed.borrow().selected_row_bits();
        if !selected.equals(&self.selection.selection()) {
            self.with_native_selection_blocked(|| {
                self.selection.set_selection(
                    &selected,
                    &gtk::Bitset::new_range(0, self.selection.n_items()),
                );
            });
        }
    }

    pub(crate) fn selection_summary(&self) -> (SelectionMode, usize) {
        self.interaction.mixed.borrow().summary()
    }

    pub(crate) fn set_on_apply(&self, callback: Rc<dyn Fn()>) {
        self.interaction.on_apply.replace(Some(callback));
    }

    pub(crate) fn set_on_edit_blocked(&self, reason: EditBlockReason) {
        self.interaction.on_edit_blocked.replace(Some(reason));
    }

    fn edit_block_reason(&self) -> Option<String> {
        (self.edits_suspended() || self.edit().is_none()).then(|| {
            self.interaction
                .on_edit_blocked
                .borrow()
                .as_ref()
                .and_then(|reason| reason())
                .unwrap_or_else(|| l10n::t("tabs.query_row_ops_readonly").to_owned())
        })
    }

    pub(crate) fn has_undo(&self) -> bool {
        !self.edits_suspended()
            && !self.owns_local_editor()
            && self.edit().is_some_and(|edit| edit.undo_available())
    }

    pub(crate) fn undo_local(&self) {
        if self.has_undo()
            && let Some(edit) = self.edit()
        {
            self.after_batch(&edit.undo());
        }
    }

    pub(crate) fn owns_local_editor(&self) -> bool {
        self.interaction.full_editor.borrow().is_some()
            || self.interaction.inline_editor.borrow().is_some()
            || self.interaction.paste_read.borrow().is_some()
            || self.interaction.paste_preview.upgrade().is_some()
    }

    pub(crate) fn clear_grid_transients(&self) {
        self.interaction.close_menu();
        self.cancel_inline();
        if let Some(edit) = self.interaction.full_editor.take() {
            edit.detach();
        }
        self.abort_paste();
        self.interaction.press.set(None);
        self.interaction.last_click.set(None);
    }

    fn dismiss_full_editor(&self) {
        let popover = self
            .interaction
            .full_editor
            .borrow()
            .as_ref()
            .map(|edit| edit.popover.clone());
        if let Some(popover) = popover {
            self.close_editor(&popover, false);
        }
    }

    fn close_editor(&self, popover: &gtk::Popover, restore_focus: bool) {
        let current = self
            .interaction
            .full_editor
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.popover == *popover);
        if !current {
            return;
        }
        let Some(edit) = self.interaction.full_editor.take() else {
            return;
        };
        self.interaction.press.set(None);
        self.interaction.last_click.set(None);
        let edited_target = edit.target;
        edit.detach();
        if restore_focus && self.grid.is_mapped() {
            let target = self
                .interaction
                .mixed
                .borrow()
                .widget_for_target(edited_target);
            if let Some(widget) = target {
                self.focus_grid_row(&widget);
            } else {
                self.grid.grab_focus();
            }
        } else if restore_focus && self.interaction.detail_view.is_mapped() {
            self.interaction.detail_view.grab_focus();
        }
        self.notify_state_changed();
    }

    fn resolve_edit(
        &self,
        target: GridTarget,
    ) -> Option<(Rc<crate::result_edit::ResultEdit>, Option<usize>, usize)> {
        if !self.root.is_mapped() {
            return None;
        }
        self.resolve_edit_target(target)
    }

    // A focus transition can hide the view while its active input is still hosted.
    fn resolve_edit_target(
        &self,
        target: GridTarget,
    ) -> Option<(Rc<crate::result_edit::ResultEdit>, Option<usize>, usize)> {
        let edit = self.edit().filter(|_| !self.edits_suspended())?;
        let (position, column) = self.interaction.mixed.borrow().resolve(target)?;
        let raw = self.store.borrow().raw_index(position);
        let column = column?;
        if raw.is_some_and(|row| !edit.can_edit_row(row)) {
            return None;
        }
        Some((edit, raw, column))
    }

    fn open_editor(self: &Rc<Self>, target: GridTarget, anchor: &gtk::Widget) {
        if self.owns_local_editor() {
            return;
        }
        if let Some(reason) = self.edit_block_reason() {
            self.set_detail(&reason);
            return;
        }
        let Some((edit, row, column)) = self.resolve_edit(target) else {
            return;
        };
        let Some(meta) = edit.columns.get(column).cloned() else {
            return;
        };
        let editor = if let Some(row) = row {
            let Some(value) = edit
                .current_values(row)
                .and_then(|values| values.into_iter().nth(column))
            else {
                return;
            };
            if value.truncated {
                return;
            }
            FullEditor {
                initial: crate::table_data::edit_text(&value),
                column: meta,
                initial_null: value.kind == ValueKind::Null as i32,
                initial_default: None,
            }
        } else {
            let Some(initial) = edit.insert_initial(column) else {
                return;
            };
            FullEditor {
                initial: initial.text,
                column: meta,
                initial_null: initial.is_null,
                initial_default: Some(initial.is_omit),
            }
        };
        let insert = row.is_none().then(|| edit.insert_id()).flatten();
        let edit = Rc::downgrade(&edit);
        let apply = Rc::downgrade(self);
        let close = Rc::downgrade(self);
        let changed = close.clone();
        self.note_input_change();
        let (popover, focus) = editor.build(
            self.root.width(),
            move |value| {
                let view = apply.upgrade().ok_or_else(stale_edit)?;
                let (current, row, column) = view.resolve_edit(target).ok_or_else(stale_edit)?;
                if !edit.ptr_eq(&Rc::downgrade(&current))
                    || (row.is_none() && insert != current.insert_id())
                {
                    return Err(stale_edit());
                }
                match (row, value) {
                    (Some(row), FullValue::Text(value)) => current.set_text(row, column, &value),
                    (Some(row), FullValue::Null) => current.set_null(row, column),
                    (None, FullValue::Text(value)) => current.set_insert_text(column, &value),
                    (None, FullValue::Null) => current.set_insert_null(column),
                    (None, FullValue::Default) => current.set_insert_omit(column),
                    (Some(_), FullValue::Default) => Err(stale_edit()),
                }?;
                view.after_batch(&row.into_iter().collect::<Vec<_>>());
                Ok(())
            },
            move |popover| {
                if let Some(view) = close.upgrade() {
                    view.close_editor(popover, true);
                }
            },
            move || {
                if let Some(view) = changed.upgrade() {
                    view.note_input_change();
                }
            },
        );
        popover.set_parent(&self.interaction.view);
        if let Some(bounds) = anchor.compute_bounds(&self.interaction.view) {
            popover.set_pointing_to(Some(&gdk::Rectangle::new(
                bounds.x() as i32,
                bounds.y() as i32,
                bounds.width() as i32,
                bounds.height() as i32,
            )));
        }
        let page = Rc::downgrade(self);
        popover.connect_closed(move |popover| {
            let page = page.clone();
            let popover = popover.downgrade();
            glib::idle_add_local_once(move || {
                if let (Some(page), Some(popover)) = (page.upgrade(), popover.upgrade())
                    && page.interaction.view.is_mapped()
                    && !popover.is_visible()
                {
                    page.close_editor(&popover, false);
                }
            });
        });
        self.interaction.full_editor.replace(Some(FullEdit {
            target,
            popover: popover.clone(),
        }));
        popover.popup();
        focus();
        self.notify_state_changed();
    }

    fn detail_position(&self) -> Option<usize> {
        let index = self.interaction.mixed.borrow().detail_row()?;
        if self
            .store
            .borrow()
            .raw_index(index)
            .is_some_and(|raw| self.edit().is_some_and(|edit| edit.is_removed(raw)))
        {
            None
        } else {
            Some(index)
        }
    }

    pub(crate) fn detail_available(&self) -> bool {
        !self.owns_local_editor() && (self.detail_mode() || self.detail_position().is_some())
    }

    pub(crate) fn detail_mode(&self) -> bool {
        self.interaction.detail_active.get()
    }

    pub(crate) fn detail_row_number(&self) -> Option<u64> {
        if !self.detail_mode() {
            return None;
        }
        let row = self.detail_position()?;
        let raw = self.store.borrow().raw_index(row)?;
        self.row_at(raw).map(|row| row.number)
    }

    pub(crate) fn toggle_detail(&self) {
        if self.detail_available() {
            self.interaction.detail_active.set(!self.detail_mode());
            self.refresh_detail();
            self.notify_state_changed();
        }
    }

    pub(super) fn refresh_detail(&self) {
        if self.detail_mode()
            && let Some(row) = self.detail_position()
        {
            let mixed = self.interaction.mixed.borrow();
            let fields: Vec<_> = self
                .column_views
                .borrow()
                .iter()
                .enumerate()
                .filter_map(|(column, spec)| {
                    Some(glib::BoxedAnyObject::new(DetailField {
                        name: spec.name.clone(),
                        target: mixed.capture(row, Some(column))?,
                    }))
                })
                .collect();
            drop(mixed);
            self.interaction.detail_store.splice(
                0,
                self.interaction.detail_store.n_items(),
                &fields,
            );
            self.interaction.view.set_visible_child_name("fields");
        } else {
            self.interaction.detail_active.set(false);
            self.interaction.reset_detail();
        }
    }

    fn install_detail_columns(self: &Rc<Self>) {
        for (value, key) in [
            (false, "data_page.detail_col_field"),
            (true, "data_page.value_label"),
        ] {
            let factory = gtk::SignalListItemFactory::new();
            let weak = Rc::downgrade(self);
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let label = grid_style::value_label();
                if value {
                    let click = gtk::GestureClick::new();
                    let item = item.downgrade();
                    let weak = weak.clone();
                    click.connect_pressed(move |gesture, count, _, _| {
                        if count == 2
                            && let (Some(view), Some(anchor), Some(item)) =
                                (weak.upgrade(), gesture.widget(), item.upgrade())
                            && let Some(field) = item.item().and_downcast::<glib::BoxedAnyObject>()
                        {
                            view.open_editor(field.borrow::<DetailField>().target, &anchor);
                        }
                    });
                    label.add_controller(click);
                }
                item.set_child(Some(&label));
            });
            let weak = Rc::downgrade(self);
            factory.connect_bind(move |_, item| {
                let (Some(view), Some(item)) =
                    (weak.upgrade(), item.downcast_ref::<gtk::ListItem>())
                else {
                    return;
                };
                let (Some(label), Some(field)) = (
                    item.child().and_downcast::<gtk::Label>(),
                    item.item().and_downcast::<glib::BoxedAnyObject>(),
                ) else {
                    return;
                };
                let field = field.borrow::<DetailField>();
                if !value {
                    label.set_text(&field.name);
                    return;
                }
                let Some((position, Some(column))) =
                    view.interaction.mixed.borrow().resolve(field.target)
                else {
                    return;
                };
                let raw = view.store.borrow().raw_index(position);
                if let Some(raw) = raw {
                    if let Some(row) = view.row_at(raw)
                        && let Some(cell) = row.cells.get(column)
                    {
                        let (deleted, dirty) = view
                            .edit()
                            .and_then(|edit| edit.row_flags(raw))
                            .unwrap_or_default();
                        grid_style::bind_value(
                            &label,
                            cell,
                            dirty.get(column).copied().unwrap_or(false),
                            deleted,
                        );
                    }
                } else if let Some(cell) =
                    view.edit().and_then(|edit| edit.insert_cell_view(column))
                {
                    label.set_text(&cell.text);
                    label.set_tooltip_text(Some(&cell.tooltip));
                }
            });
            factory.connect_unbind(|_, item| {
                if let Some(label) = item
                    .downcast_ref::<gtk::ListItem>()
                    .and_then(gtk::ListItem::child)
                    .and_downcast::<gtk::Label>()
                {
                    grid_style::reset_value(&label);
                }
            });
            let column = gtk::ColumnViewColumn::new(Some(l10n::t(key)), Some(factory));
            column.set_expand(value);
            self.interaction.detail_view.append_column(&column);
        }
    }

    fn open_context_menu(self: &Rc<Self>, x: f64, y: f64) {
        let (mode, count) = self.selection_summary();
        let cells = mode == SelectionMode::Cells;
        let single = if cells && count == 1 {
            self.focused_cell()
        } else {
            None
        };
        let editable_cell = single
            .as_ref()
            .and_then(|(target, _)| self.resolve_edit(*target))
            .is_some();
        let menu_label = l10n::t(if cells {
            "data_page.cell_menu"
        } else {
            "data_page.row_menu_label"
        });
        let mut entries = Vec::new();
        let add = |entries: &mut Vec<Entry>,
                   key: &'static str,
                   enabled,
                   action: fn(&Rc<Self>) -> Result<(), String>| {
            let weak = Rc::downgrade(self);
            let stamp = self.interaction.mixed.borrow().command_stamp();
            entries.push(Entry::action(
                l10n::t(key),
                enabled,
                Rc::new(move || {
                    if let Some(view) = weak.upgrade()
                        && view.interaction.mixed.borrow().command_stamp() == stamp
                    {
                        view.report_grid_result(action(&view));
                    }
                }),
            ));
        };
        add(
            &mut entries,
            if cells {
                "data_page.menu_copy_cell"
            } else {
                "data_page.menu_copy_rows"
            },
            self.copy_available(false),
            |view| view.copy_grid(false),
        );
        if !cells {
            if !self.preview_read_only {
                add(
                    &mut entries,
                    "data_page.menu_copy_insert",
                    self.copy_available(true),
                    |view| view.copy_grid(true),
                );
            }
            add(
                &mut entries,
                "data_page.menu_row_details",
                self.detail_available(),
                |view| {
                    view.toggle_detail();
                    Ok(())
                },
            );
        }
        if cells && !self.preview_read_only {
            add(
                &mut entries,
                "data_page.menu_paste_cell",
                self.paste_available().is_ok(),
                |view| view.start_paste(),
            );
            add(
                &mut entries,
                "data_page.menu_edit_cell",
                editable_cell,
                |view| {
                    let (target, widget) = view.focused_cell().ok_or_else(stale_edit)?;
                    view.start_grid_editor(target, &widget);
                    Ok(())
                },
            );
            add(
                &mut entries,
                "data_page.menu_open_editor",
                editable_cell,
                |view| {
                    let (target, widget) = view.focused_cell().ok_or_else(stale_edit)?;
                    view.open_editor(target, &widget);
                    Ok(())
                },
            );
            add(
                &mut entries,
                "data_page.menu_set_null",
                editable_cell,
                |view| {
                    let (target, _) = view.focused_cell().ok_or_else(stale_edit)?;
                    let (edit, row, column) = view.resolve_edit(target).ok_or_else(stale_edit)?;
                    if let Some(row) = row {
                        edit.set_null(row, column)?;
                    } else {
                        edit.set_insert_null(column)?;
                    }
                    view.after_batch(&row.into_iter().collect::<Vec<_>>());
                    Ok(())
                },
            );
            add(
                &mut entries,
                "data_page.menu_revert_cell",
                editable_cell,
                |view| {
                    let (target, _) = view.focused_cell().ok_or_else(stale_edit)?;
                    let (edit, row, column) = view.resolve_edit(target).ok_or_else(stale_edit)?;
                    if let Some(row) = row {
                        edit.revert_cell(row, column)?;
                    } else {
                        edit.set_insert_omit(column)?;
                    }
                    view.after_batch(&row.into_iter().collect::<Vec<_>>());
                    Ok(())
                },
            );
        } else if !self.preview_read_only {
            add(
                &mut entries,
                "data_page.menu_revert_rows",
                self.edit().is_some() && !self.edits_suspended(),
                |view| {
                    if view.edits_suspended() {
                        return Err(stale_edit());
                    }
                    let edit = view.edit().ok_or_else(stale_edit)?;
                    let rows = view.selected_rows();
                    let touched = edit.revert_rows(&rows)?;
                    if rows.is_empty() && view.insert_row_index().is_some() {
                        edit.revert_insert()?;
                    }
                    view.after_batch(&touched);
                    Ok(())
                },
            );
            add(
                &mut entries,
                "data_page.menu_delete_row",
                self.delete_available(),
                |view| {
                    if view.delete_available()
                        && let Some(edit) = view.edit()
                    {
                        let rows = view.selected_rows();
                        edit.delete(&rows)?;
                        view.after_batch(&rows);
                    }
                    Ok(())
                },
            );
        }
        self.interaction.close_menu();
        let menu = ContextMenu::popup_sections(&self.grid, x, y, Some(menu_label), [entries]);
        let view = Rc::downgrade(self);
        let shown = Rc::downgrade(&menu);
        menu.connect_closed(move || {
            if let Some(view) = view.upgrade()
                && view
                    .interaction
                    .menu
                    .borrow()
                    .as_ref()
                    .is_some_and(|current| shown.ptr_eq(&Rc::downgrade(current)))
            {
                view.interaction.menu.take();
            }
        });
        self.interaction.menu.replace(Some(menu));
    }

    fn report_grid_result(&self, result: Result<(), String>) {
        if let Err(message) = result {
            self.set_detail(&message);
        }
    }
}

fn stale_edit() -> String {
    l10n::t("data_page.stale_edit_target").to_owned()
}
