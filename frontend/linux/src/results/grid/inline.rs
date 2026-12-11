//! Workspace-owned input for recycled result cells.

use super::{ResultsView, stale_edit};
use crate::data_page::editing::InlineInput;
use crate::data_page::selection::GridTarget;
use crate::l10n;
use gtk::{gdk, prelude::*};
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
            && !value.truncated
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
            let weak = Rc::downgrade(self);
            input.connect_blur(move || {
                if let Some(view) = weak.upgrade() {
                    view.finish_inline_blur();
                }
            });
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

    pub(crate) fn has_inline_input(&self) -> bool {
        self.interaction.inline_editor.borrow().is_some()
    }

    pub(in crate::results) fn finish_inline_blur(&self) {
        let ready = self
            .interaction
            .inline_editor
            .borrow()
            .as_ref()
            .is_some_and(|edit| !edit.input.composing());
        if ready {
            self.confirm_inline(false);
        }
    }

    pub(crate) fn finish_inline_input(&self) -> bool {
        if !self.has_inline_input() {
            return true;
        }
        self.confirm_inline(true).is_some()
    }

    fn confirm_inline(&self, restore_focus: bool) -> Option<(usize, usize)> {
        if self
            .interaction
            .inline_editor
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.input.composing())
        {
            self.set_detail(l10n::t("data_page.inline_finish_composition"));
            return None;
        }
        match self.stage_inline() {
            Ok(location) => Some(location),
            Err(error) => {
                if let Some(edit) = self.interaction.inline_editor.borrow().as_ref() {
                    edit.input.show_error(&error);
                    if restore_focus && edit.input.widget().is_mapped() {
                        edit.input.focus();
                    }
                }
                self.set_detail(&error);
                None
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
        if mods == gdk::ModifierType::CONTROL_MASK && matches!(key, gdk::Key::s | gdk::Key::S) {
            return None;
        }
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
        let Some((row, column)) = self.confirm_inline(true) else {
            return Some(true);
        };
        let backwards =
            key == gdk::Key::ISO_Left_Tab || mods.contains(gdk::ModifierType::SHIFT_MASK);
        let next = if tab {
            self.next_editable_cell(row, column, backwards)
        } else {
            let next_row = (row + 1).min(self.selection.n_items().saturating_sub(1) as usize);
            self.interaction
                .mixed
                .borrow()
                .capture(next_row, Some(column))
                .map(|target| (next_row, column, target))
        };
        if let Some((row, column, target)) = next {
            self.interaction
                .mixed
                .borrow_mut()
                .select(target, gdk::ModifierType::empty());
            self.publish_selection();
            if let Some((_, widget)) = self.focused_cell() {
                self.scroll_to_target(row as u32, Some(column));
                self.focus_grid_row(&widget);
            } else {
                let column = self.columns.borrow().get(column + 1).cloned();
                self.grid.scroll_to(
                    row as u32,
                    column.as_ref(),
                    gtk::ListScrollFlags::FOCUS,
                    None,
                );
            }
        } else {
            self.grid.grab_focus();
            if tab && let Some(window) = self.grid.root().and_downcast::<gtk::Window>() {
                window.child_focus(if backwards {
                    gtk::DirectionType::TabBackward
                } else {
                    gtk::DirectionType::TabForward
                });
            }
        }
        Some(true)
    }

    fn next_editable_cell(
        &self,
        row: usize,
        column: usize,
        backwards: bool,
    ) -> Option<(usize, usize, GridTarget)> {
        let fields = self.interaction.mixed.borrow().visible_fields();
        let width = fields.len();
        let start = row * width + fields.iter().position(|&field| field == column)?;
        let end = self.selection.n_items() as usize * width;
        let eligible = |index: usize| {
            let row = index / width;
            let column = fields[index % width];
            let target = self.interaction.mixed.borrow().capture(row, Some(column))?;
            let (edit, _, _) = self.resolve_edit(target)?;
            edit.columns
                .get(column)?
                .type_not_editable_reason()
                .is_none()
                .then_some((row, column, target))
        };
        if backwards {
            (0..start).rev().find_map(eligible)
        } else {
            (start + 1..end).find_map(eligible)
        }
    }
}
