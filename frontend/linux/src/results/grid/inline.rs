//! Workspace-owned input for recycled result cells.

use super::{ResultsView, stale_edit};
use crate::data_page::editing::InlineInput;
use crate::data_page::selection::GridTarget;
use crate::l10n;
use gtk::{gdk, glib, prelude::*};
use std::rc::Rc;

pub(super) struct Edit {
    target: GridTarget,
    input: InlineInput,
}

impl ResultsView {
    pub(super) fn start_grid_editor(self: &Rc<Self>, target: GridTarget, anchor: &gtk::Widget) {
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
        if let Some(row) = row
            && let Some(label) = anchor.downcast_ref::<gtk::Label>()
            && let Some(meta) = edit.columns.get(column)
            && let Some(value) = edit
                .current_values(row)
                .and_then(|values| values.into_iter().nth(column))
            && let Some(input) = InlineInput::build(&value, meta, label)
        {
            input
                .widget()
                .update_property(&[gtk::accessible::Property::Label(l10n::t(
                    "data_page.inline_value",
                ))]);
            self.note_input_change();
            let weak = Rc::downgrade(self);
            input.connect_input_changed(move || {
                if let Some(view) = weak.upgrade() {
                    view.note_input_change();
                }
            });
            let focus = gtk::EventControllerFocus::new();
            let weak = Rc::downgrade(self);
            focus.connect_leave(move |focus| {
                let Some(host) = focus.widget().and_then(|widget| widget.parent()) else {
                    return;
                };
                let weak = weak.clone();
                let focus = focus.downgrade();
                let host = host.downgrade();
                // GTK may emit leave while recycling or removing the input. Wait
                // for the transition, then stage only if that input is still hosted.
                glib::idle_add_local_once(move || {
                    if let (Some(view), Some(focus), Some(host)) =
                        (weak.upgrade(), focus.upgrade(), host.upgrade())
                        && !focus.contains_focus()
                        && focus.widget().and_then(|widget| widget.parent()) == Some(host)
                    {
                        view.finish_inline_blur();
                    }
                });
            });
            input.widget().add_controller(focus);
            self.interaction
                .inline_editor
                .replace(Some(Edit { target, input }));
            self.mount_inline(target, label, true);
            self.notify_state_changed();
        } else {
            self.open_editor(target, anchor);
        }
    }

    pub(in crate::results) fn mount_inline(
        &self,
        target: GridTarget,
        label: &gtk::Label,
        focus: bool,
    ) {
        let active = self.interaction.inline_editor.borrow();
        let Some(edit) = active.as_ref().filter(|edit| edit.target == target) else {
            return;
        };
        if let Some(host) = label.parent().and_downcast::<gtk::Overlay>()
            && edit.input.widget().parent().is_none()
        {
            edit.input.mount(label, &host);
        }
        if focus {
            edit.input.focus();
        }
    }

    pub(in crate::results) fn unbind_inline(&self, label: &gtk::Label) {
        if let Some(edit) = self.interaction.inline_editor.borrow().as_ref()
            && edit.input.widget().parent() == label.parent()
        {
            edit.input.unmount();
        }
    }

    fn stage_inline(&self) -> Result<(usize, usize), String> {
        let (target, value) = self
            .interaction
            .inline_editor
            .borrow()
            .as_ref()
            .map(|edit| (edit.target, edit.input.text()))
            .ok_or_else(stale_edit)?;
        let (edit, Some(row), column) = self.resolve_edit_target(target).ok_or_else(stale_edit)?
        else {
            return Err(stale_edit());
        };
        edit.set_text(row, column, &value)?;
        self.cancel_inline();
        self.after_edit(row);
        let position = self.store.borrow().visible_index(row);
        Ok((position, column))
    }

    pub(super) fn finish_inline_click(&self, widget: &gtk::Widget) -> bool {
        let active = self.interaction.inline_editor.borrow();
        let Some(edit) = active.as_ref() else {
            return true;
        };
        if widget == edit.input.widget() || widget.is_ancestor(edit.input.widget()) {
            return false;
        }
        if edit.input.composing() {
            return false;
        }
        drop(active);
        self.try_stage_inline()
    }

    pub(in crate::results) fn finish_inline_blur(&self) {
        let ready = self
            .interaction
            .inline_editor
            .borrow()
            .as_ref()
            .is_some_and(|edit| !edit.input.composing());
        if ready {
            self.try_stage_inline();
        }
    }

    fn try_stage_inline(&self) -> bool {
        match self.stage_inline() {
            Ok(_) => true,
            Err(error) => {
                self.set_detail(&error);
                false
            }
        }
    }

    pub(super) fn inline_owns_click(&self, x: f64, y: f64) -> bool {
        self.interaction
            .inline_editor
            .borrow()
            .as_ref()
            .is_some_and(|edit| {
                self.grid
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .is_some_and(|widget| {
                        widget == *edit.input.widget() || widget.is_ancestor(edit.input.widget())
                    })
            })
    }

    pub(super) fn cancel_inline(&self) {
        if let Some(edit) = self.interaction.inline_editor.take() {
            edit.input.unmount();
            self.notify_state_changed();
        }
    }

    pub(super) fn inline_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> Option<bool> {
        let active = self.interaction.inline_editor.borrow();
        let edit = active.as_ref()?;
        if edit.input.composing()
            || mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK)
        {
            return Some(false);
        }
        drop(active);
        if key == gdk::Key::Escape {
            self.cancel_inline();
            if let Some((_, widget)) = self.focused_cell() {
                self.focus_grid_row(&widget);
            }
            return Some(true);
        }
        let tab = matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab);
        if !tab && !matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
            return Some(false);
        }
        match self.stage_inline() {
            Ok((row, column)) => {
                let target = if tab {
                    let fields = self.interaction.mixed.borrow().visible_fields();
                    let current = fields.iter().position(|&field| field == column)?;
                    let index = row * fields.len() + current;
                    let previous = key == gdk::Key::ISO_Left_Tab
                        || mods.contains(gdk::ModifierType::SHIFT_MASK);
                    let next = if previous {
                        index.checked_sub(1)
                    } else {
                        Some(index + 1)
                    };
                    next.filter(|&next| next < self.selection.n_items() as usize * fields.len())
                        .map(|next| (next / fields.len(), fields[next % fields.len()]))
                } else {
                    Some((
                        (row + 1).min(self.selection.n_items().saturating_sub(1) as usize),
                        column,
                    ))
                };
                let target = target.and_then(|(row, column)| {
                    self.interaction
                        .mixed
                        .borrow()
                        .capture(row, Some(column))
                        .map(|target| (row, column, target))
                });
                if let Some((row, column, target)) = target {
                    self.interaction
                        .mixed
                        .borrow_mut()
                        .select(target, gdk::ModifierType::empty());
                    self.publish_selection();
                    self.scroll_to_target(row as u32, Some(column));
                    if let Some((_, widget)) = self.focused_cell() {
                        self.focus_grid_row(&widget);
                    }
                    Some(true)
                } else {
                    self.grid.grab_focus();
                    Some(!tab)
                }
            }
            Err(error) => {
                self.set_detail(&error);
                Some(true)
            }
        }
    }
}
