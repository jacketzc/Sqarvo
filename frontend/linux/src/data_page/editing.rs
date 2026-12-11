//! Workspace-owned edit sessions. A recycled cell only hosts the current input widget.

use super::{DataPage, EditTarget, Gap, gap, l10n};
use crate::backend::table::TableColumn;
use crate::proto::common::v1::{ColumnTypeKind, ColumnValue, ValueKind};
use gtk::{gdk, glib, prelude::*};
use std::cell::Cell;
use std::rc::Rc;

pub(super) enum ActiveEdit {
    Inline {
        target: EditTarget,
        input: InlineInput,
    },
    Full {
        target: EditTarget,
        popover: gtk::Popover,
    },
}

pub(crate) enum InlineInput {
    Text {
        editor: gtk::Text,
        preedit: Rc<Cell<bool>>,
    },
    Boolean {
        check: gtk::CheckButton,
        active: bool,
        original: String,
        integer_affinity: bool,
    },
}

impl InlineInput {
    pub(crate) fn connect_input_changed(&self, changed: impl Fn() + 'static) {
        match self {
            Self::Text { editor, .. } => {
                editor.connect_changed(move |_| changed());
            }
            Self::Boolean { check, .. } => {
                check.connect_toggled(move |_| changed());
            }
        }
    }

    pub(crate) fn connect_blur(&self, finish: impl Fn() + 'static) {
        let focus = gtk::EventControllerFocus::new();
        let finish = Rc::new(finish);
        focus.connect_leave(move |focus| {
            let Some(host) = focus.widget().and_then(|widget| widget.parent()) else {
                return;
            };
            let finish = Rc::clone(&finish);
            let focus = focus.downgrade();
            let host = host.downgrade();
            // Recycling and page switches can unmount the input as focus leaves.
            glib::idle_add_local_once(move || {
                if let (Some(focus), Some(host)) = (focus.upgrade(), host.upgrade())
                    && !focus.contains_focus()
                    && host.is_mapped()
                    && focus.widget().and_then(|widget| widget.parent()) == Some(host)
                {
                    finish();
                }
            });
        });
        self.widget().add_controller(focus);
    }

    pub(crate) fn show_error(&self, message: &str) {
        self.widget()
            .update_state(&[gtk::accessible::State::Invalid(
                gtk::AccessibleInvalidState::True,
            )]);
        self.widget().set_tooltip_text(Some(message));
        self.widget().add_css_class("error");
    }

    pub(crate) fn build(
        value: &ColumnValue,
        column: &TableColumn,
        label: &gtk::Label,
    ) -> Option<Self> {
        let text = crate::table_data::edit_text(value);
        let kind = ValueKind::try_from(value.kind).ok()?;
        use ColumnTypeKind::*;
        let integer_affinity = column.kind == ColumnTypeInteger
            && ["BOOL", "BOOLEAN"]
                .iter()
                .any(|name| column.type_label.eq_ignore_ascii_case(name));
        if (column.kind == ColumnTypeBoolean || integer_affinity) && kind != ValueKind::Null {
            use crate::proto::common::v1::column_value::Value;
            let parsed = crate::table_data::parse_cell_input(&text, column).ok()?;
            let active = match parsed.value? {
                Value::BoolValue(value) => value,
                Value::Int64Value(value @ (0 | 1)) if integer_affinity => value == 1,
                Value::Uint64Value(value @ (0 | 1)) if integer_affinity => value == 1,
                _ => return None,
            };
            return Some(InlineInput::Boolean {
                check: gtk::CheckButton::builder().active(active).build(),
                active,
                original: text,
                integer_affinity,
            });
        }
        match (column.kind, kind) {
            (
                ColumnTypeInteger | ColumnTypeFloat | ColumnTypeDecimal | ColumnTypeText,
                ValueKind::Int64
                | ValueKind::Uint64
                | ValueKind::Float64
                | ValueKind::Decimal
                | ValueKind::Text,
            ) if crate::table_data::DateTimeField::for_column(column).is_none()
                && !multiline(column, &text) =>
            {
                let editor = gtk::Text::builder()
                    .text(text)
                    .accessible_role(gtk::AccessibleRole::TextBox)
                    .xalign(label.xalign())
                    .width_chars(1)
                    .max_width_chars(1)
                    .enable_undo(true)
                    .build();
                editor.add_css_class("sqarvo-cell");
                editor.add_css_class("sqarvo-inline-text");
                for class in ["sqarvo-cell-mono", "sqarvo-cell-number"] {
                    if label.has_css_class(class) {
                        editor.add_css_class(class);
                    }
                }
                editor.set_position(-1);
                let preedit = Rc::new(Cell::new(false));
                let composing = Rc::clone(&preedit);
                editor.connect_preedit_changed(move |_, value| composing.set(!value.is_empty()));
                Some(InlineInput::Text { editor, preedit })
            }
            _ => None,
        }
    }

    pub(crate) fn composing(&self) -> bool {
        matches!(self, Self::Text { preedit, .. } if preedit.get())
    }

    pub(crate) fn mount(&self, label: &gtk::Label, host: &gtk::Overlay) {
        host.add_overlay(self.widget());
        if matches!(self, Self::Text { .. })
            && let Some(cell) = host.parent()
        {
            cell.add_css_class("sqarvo-cell-editing");
        }
        label.set_opacity(0.0);
        label.update_state(&[gtk::accessible::State::Hidden(true)]);
    }

    pub(crate) fn unmount(&self) {
        if let Some(host) = self.widget().parent().and_downcast::<gtk::Overlay>() {
            if matches!(self, Self::Text { .. })
                && let Some(cell) = host.parent()
            {
                cell.remove_css_class("sqarvo-cell-editing");
            }
            host.remove_overlay(self.widget());
            if let Some(label) = host.child() {
                label.set_opacity(1.0);
                label.reset_state(gtk::AccessibleState::Hidden);
            }
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Widget {
        match self {
            Self::Text { editor, .. } => editor.upcast_ref(),
            Self::Boolean { check, .. } => check.upcast_ref(),
        }
    }

    pub(crate) fn text(&self) -> String {
        match self {
            Self::Text { editor, .. } => editor.text().to_string(),
            Self::Boolean {
                check,
                active,
                original,
                integer_affinity,
            } => {
                if check.is_active() == *active {
                    original.clone()
                } else if *integer_affinity {
                    u8::from(check.is_active()).to_string()
                } else {
                    check.is_active().to_string()
                }
            }
        }
    }

    pub(crate) fn focus(&self) {
        match self {
            Self::Text { editor, .. } => {
                editor.grab_focus_without_selecting();
            }
            Self::Boolean { check, .. } => {
                check.grab_focus();
            }
        }
    }
}

fn multiline(column: &TableColumn, text: &str) -> bool {
    let name = column
        .type_label
        .split(['(', ' '])
        .next()
        .unwrap_or_default();
    column.kind == ColumnTypeKind::ColumnTypeJson
        || column.kind == ColumnTypeKind::ColumnTypeText
            && (!["CHAR", "CHARACTER", "VARCHAR", "NCHAR", "NVARCHAR"]
                .iter()
                .any(|kind| name.eq_ignore_ascii_case(kind))
                || text.len() > 256
                || text.contains(['\r', '\n']))
}

impl DataPage {
    pub(super) fn has_active_edit(&self) -> bool {
        self.active_edit.borrow().is_some()
    }

    pub(super) fn guard_active_edit(&self) -> bool {
        if !self.has_active_edit() {
            return false;
        }
        self.set_status(l10n::t("data_page.edit_pending"), "warning");
        true
    }

    pub(super) fn start_grid_editor(self: &Rc<Self>, row: usize, field: usize, label: &gtk::Label) {
        if self.guard_active_edit() {
            return;
        }
        if let Some(reason) = self.edit_block_reason(row, field) {
            self.set_status(&reason, "warning");
            return;
        }
        let inline = self.draft.borrow().as_ref().and_then(|draft| {
            let value = draft.rows().get(row)?.current.get(field)?;
            let column = draft.columns().get(field)?;
            InlineInput::build(value, column, label)
        });
        let Some(input) = inline else {
            self.open_editor(row, field, label.upcast_ref());
            return;
        };
        let Some(target) = self.capture_edit_target(row, field) else {
            return;
        };
        input
            .widget()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "data_page.inline_value",
            ))]);
        self.note_input_change();
        let weak = Rc::downgrade(self);
        input.connect_input_changed(move || {
            if let Some(page) = weak.upgrade() {
                page.note_input_change();
            }
        });
        let weak = Rc::downgrade(self);
        input.connect_blur(move || {
            if let Some(page) = weak.upgrade()
                && !page.edit_parked_focus.get()
                && !page.inline_preediting()
            {
                let _ = page.stage_inline(false);
            }
        });
        self.active_edit
            .replace(Some(ActiveEdit::Inline { target, input }));
        self.mount_inline(label, target, true);
        self.update_buttons();
    }

    pub(super) fn active_edit_field(&self) -> Option<usize> {
        let target = match self.active_edit.borrow().as_ref()? {
            ActiveEdit::Inline { target, .. } | ActiveEdit::Full { target, .. } => *target,
        };
        Self::edit_target_field(target)
    }

    pub(super) fn inline_preediting(&self) -> bool {
        matches!(self.active_edit.borrow().as_ref(),
            Some(ActiveEdit::Inline { input: InlineInput::Text { preedit, .. }, .. }) if preedit.get())
    }

    pub(super) fn edit_scroll(&self) -> &gtk::ScrolledWindow {
        if self.detail_mode() {
            &self.detail_scroll
        } else {
            &self.grid_scroll
        }
    }

    pub(super) fn park_inline_focus(&self) {
        let scroll = self.edit_scroll();
        if scroll
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| self.inline_contains(&focus))
        {
            self.edit_parked_focus.set(true);
            scroll.grab_focus();
        }
    }

    pub(super) fn mount_inline(&self, label: &gtk::Label, target: EditTarget, focus: bool) {
        let active = self.active_edit.borrow();
        let Some(ActiveEdit::Inline {
            target: current,
            input,
        }) = active.as_ref()
        else {
            return;
        };
        if *current != target {
            return;
        }
        if input.widget().parent().is_some() {
            if focus {
                input.focus();
            }
            return;
        }
        let Some(host) = label.parent().and_downcast::<gtk::Overlay>() else {
            return;
        };
        input.mount(label, &host);
        if focus {
            input.focus();
        }
    }

    fn unmount_input(input: &InlineInput) {
        input.unmount();
    }

    pub(super) fn unmount_inline(&self, only: Option<&gtk::Label>) {
        let active = self.active_edit.borrow();
        if let Some(ActiveEdit::Inline { input, .. }) = active.as_ref()
            && (only.is_none() || input.widget().parent() == only.and_then(WidgetExt::parent))
        {
            Self::unmount_input(input);
        }
    }

    pub(super) fn inline_target(&self) -> Option<EditTarget> {
        match self.active_edit.borrow().as_ref() {
            Some(ActiveEdit::Inline { target, .. }) => Some(*target),
            _ => None,
        }
    }

    pub(super) fn inline_contains(&self, widget: &gtk::Widget) -> bool {
        matches!(self.active_edit.borrow().as_ref(),
            Some(ActiveEdit::Inline { input, .. }) if widget == input.widget() || widget.is_ancestor(input.widget()))
    }

    pub(super) fn finish_inline(self: &Rc<Self>) -> Result<(usize, usize), String> {
        self.stage_inline(true)
    }

    fn stage_inline(self: &Rc<Self>, restore_focus: bool) -> Result<(usize, usize), String> {
        if self.inline_preediting() {
            let message = l10n::t("data_page.inline_finish_composition");
            self.set_status(message, "warning");
            return Err(message.to_owned());
        }
        let (target, text) = match self.active_edit.borrow().as_ref() {
            Some(ActiveEdit::Inline { target, input }) => (*target, input.text()),
            _ => return Err(l10n::t("data_page.stale_edit_target").to_owned()),
        };
        // The editor remains installed until validation succeeds.
        let result = self
            .resolve_inline_target(target)
            .and_then(|(row, column)| {
                self.stage_cell_text(row, column, &text)?;
                Ok((row, column))
            });
        match result {
            Ok((row, column)) => {
                self.cancel_active_edit();
                self.publish_cell_edit(row, column);
                Ok((row, column))
            }
            Err(message) => {
                if let Some(ActiveEdit::Inline { input, .. }) = self.active_edit.borrow().as_ref() {
                    input.show_error(&message);
                    if restore_focus {
                        input.focus();
                    }
                }
                self.set_status(&message, "error");
                Err(message)
            }
        }
    }

    pub(super) fn cancel_active_edit(&self) {
        self.park_inline_focus();
        self.edit_parked_focus.set(false);
        let edit = self.active_edit.take();
        match edit {
            Some(ActiveEdit::Inline { input, .. }) => Self::unmount_input(&input),
            Some(ActiveEdit::Full { popover, .. }) => {
                self.full_edit_suspended.set(false);
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            None => return,
        }
        self.update_buttons();
    }

    pub(super) fn cancel_full_on_grid_click(&self) {
        if matches!(
            self.active_edit.borrow().as_ref(),
            Some(ActiveEdit::Full { .. })
        ) {
            self.cancel_active_edit();
        }
    }

    pub(super) fn suspend_full_editor(&self) {
        if matches!(
            self.active_edit.borrow().as_ref(),
            Some(ActiveEdit::Full { .. })
        ) {
            self.full_edit_suspended.set(true);
        }
    }

    pub(super) fn resume_full_editor(self: &Rc<Self>) {
        if !self.full_edit_suspended.get() {
            return;
        }
        let page = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(page) = page.upgrade().filter(|page| page.root.is_mapped()) else {
                return;
            };
            if page.full_edit_suspended.replace(false)
                && let Some(ActiveEdit::Full { popover, .. }) = page.active_edit.borrow().as_ref()
            {
                popover.popup();
            }
        });
    }

    fn has_full_popover(&self, popover: &gtk::Popover) -> bool {
        matches!(self.active_edit.borrow().as_ref(),
            Some(ActiveEdit::Full { popover: current, .. }) if current == popover)
    }

    fn close_full_editor(&self, popover: &gtk::Popover) {
        if self.has_full_popover(popover) {
            self.cancel_active_edit();
        }
    }

    pub(super) fn install_full_editor(
        self: &Rc<Self>,
        target: EditTarget,
        anchor: &gtk::Widget,
        popover: &gtk::Popover,
    ) {
        // Anchor to the workspace rather than a virtualized list item.
        popover.set_parent(&self.view_stack);
        if let Some(bounds) = anchor.compute_bounds(&self.view_stack) {
            popover.set_pointing_to(Some(&gdk::Rectangle::new(
                bounds.x() as i32,
                bounds.y() as i32,
                bounds.width() as i32,
                bounds.height() as i32,
            )));
        }
        let page = Rc::downgrade(self);
        popover.connect_closed(move |popover| {
            // GTK also closes the native surface when its workspace unmaps. Defer
            // classification until the parent has completed the map transition.
            let page = page.clone();
            let popover = popover.downgrade();
            glib::idle_add_local_once(move || {
                if let (Some(page), Some(popover)) = (page.upgrade(), popover.upgrade())
                    && page.root.is_mapped()
                    && !page.full_edit_suspended.get()
                    && !popover.is_visible()
                {
                    page.close_full_editor(&popover);
                }
            });
        });
        self.active_edit.replace(Some(ActiveEdit::Full {
            target,
            popover: popover.clone(),
        }));
        self.update_buttons();
        popover.popup();
    }

    pub(super) fn full_edit_matches(&self, target: EditTarget) -> bool {
        matches!(self.active_edit.borrow().as_ref(), Some(ActiveEdit::Full { target: current, .. }) if *current == target)
    }
}

pub(crate) enum FullValue {
    Text(String),
    Null,
    Default,
}

pub(crate) struct FullEditor {
    pub(crate) initial: String,
    pub(crate) column: TableColumn,
    pub(crate) initial_null: bool,
    /// None for loaded rows, Some(true) for an omitted insert field.
    pub(crate) initial_default: Option<bool>,
}

impl FullEditor {
    pub(super) fn present(
        self,
        page: &Rc<DataPage>,
        target: EditTarget,
        anchor: &gtk::Widget,
        apply_value: impl Fn(FullValue) -> Result<(), String> + 'static,
    ) {
        let weak = Rc::downgrade(page);
        let on_change = weak.clone();
        page.note_input_change();
        let (popover, focus) = self.build(
            page.root.width(),
            apply_value,
            move |popover| {
                if let Some(page) = weak.upgrade() {
                    page.close_full_editor(popover);
                }
            },
            move || {
                if let Some(page) = on_change.upgrade() {
                    page.note_input_change();
                }
            },
        );
        page.install_full_editor(target, anchor, &popover);
        focus();
    }

    /// Build the native Field/Value editor; each grid supplies its own target guard.
    pub(crate) fn build(
        self,
        available_width: i32,
        apply_value: impl Fn(FullValue) -> Result<(), String> + 'static,
        close: impl Fn(&gtk::Popover) + 'static,
        changed: impl Fn() + 'static,
    ) -> (gtk::Popover, impl FnOnce()) {
        let Self {
            initial,
            column,
            initial_null,
            initial_default,
        } = self;
        let inserting = initial_default.is_some();
        let popover = gtk::Popover::builder()
            .autohide(false)
            .has_arrow(true)
            .build();
        popover.add_css_class("table-tool-panel");
        popover.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.editor_a11y",
        ))]);
        let title = gtk::Label::new(Some(&l10n::tf(
            if inserting {
                "data_page.insert_editor_heading"
            } else {
                "data_page.editor_heading"
            },
            &[("column_name", column.name.clone())],
        )));
        title.add_css_class("table-tool-title");
        title.set_xalign(0.0);
        let subtitle = gtk::Label::new(Some(&column.type_label));
        subtitle.set_xalign(0.0);
        subtitle.add_css_class("table-tool-caption");

        let entry = gtk::Entry::builder().text(&initial).hexpand(true).build();
        entry.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.editor_value",
        ))]);
        let warning = message_label("dim-label");
        let picker = crate::table_data::DateTimeField::for_column(&column)
            .map(|field| crate::datetime_picker::attach(field, &entry, &warning));
        let mut text_buffer = None;
        let mut text_view = None;
        let input: gtk::Widget = if let Some(picker) = picker {
            picker.upcast()
        } else if multiline(&column, &initial) {
            let view = gtk::TextView::builder()
                .wrap_mode(gtk::WrapMode::WordChar)
                .accepts_tab(false)
                .build();
            view.update_property(&[gtk::accessible::Property::Label(l10n::t(
                "data_page.editor_value",
            ))]);
            let buffer = view.buffer();
            buffer.set_enable_undo(false);
            buffer.set_text(&initial);
            buffer.set_enable_undo(true);
            buffer.place_cursor(&buffer.end_iter());
            text_buffer = Some(buffer);
            let scroll = super::tool_scroll(&view);
            text_view = Some(view);
            scroll.upcast()
        } else {
            entry.clone().upcast()
        };

        let null = gtk::CheckButton::with_label(l10n::t(if inserting {
            "data_page.insert_null_check"
        } else {
            "data_page.editor_null_check"
        }));
        null.set_sensitive(column.nullable);
        null.set_active(initial_null);
        let value =
            inserting.then(|| gtk::CheckButton::with_label(l10n::t("data_page.editor_value")));
        let omit = value.as_ref().map(|value| {
            null.set_group(Some(value));
            let omit = gtk::CheckButton::with_label(l10n::t("data_page.insert_omit_check"));
            omit.set_group(Some(value));
            if initial_default == Some(true) {
                omit.set_active(true);
            } else if initial_null {
                null.set_active(true);
            } else {
                value.set_active(true);
            }
            omit
        });
        if let Some(value) = value.as_ref() {
            input.set_sensitive(value.is_active());
            let input = input.clone();
            value.connect_toggled(move |value| input.set_sensitive(value.is_active()));
        } else {
            input.set_sensitive(!initial_null);
            let input = input.clone();
            null.connect_toggled(move |null| input.set_sensitive(!null.is_active()));
        }
        let changed = Rc::new(changed);
        let on_change = Rc::clone(&changed);
        null.connect_toggled(move |_| on_change());
        if let Some(omit) = &omit {
            let on_change = Rc::clone(&changed);
            omit.connect_toggled(move |_| on_change());
        }
        if let Some(buffer) = &text_buffer {
            buffer.connect_changed(move |_| changed());
        } else {
            entry.connect_changed(move |_| changed());
        }

        let error = message_label("error");
        let cancel = gtk::Button::with_label(l10n::t("data_page.btn_cancel"));
        let apply = gtk::Button::with_label(l10n::t("data_page.btn_apply"));
        apply.add_css_class("table-tool-button");
        apply.add_css_class("table-tool-primary");
        cancel.add_css_class("table-tool-button");
        cancel.add_css_class("table-tool-secondary");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        buttons.set_halign(gtk::Align::End);
        buttons.add_css_class("table-tool-footer");
        buttons.append(&cancel);
        buttons.append(&apply);
        let card = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        let m = super::metrics();
        let available = available_width;
        let width = if available > 0 {
            available
        } else {
            m.table_tool_panel_width
        };
        card.set_size_request(m.table_tool_panel_width.min(width), -1);
        card.append(&title);
        card.append(&subtitle);
        if let Some(value) = &value {
            let modes = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
            modes.append(value);
            modes.append(&null);
            if let Some(omit) = &omit {
                modes.append(omit);
            }
            card.append(&modes);
        }
        card.append(&input);
        card.append(&warning);
        if !inserting {
            card.append(&null);
        }
        card.append(&error);
        card.append(&buttons);
        popover.set_child(Some(&card));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let weak = popover.downgrade();
        let close = Rc::new(close);
        let close_for_keys = Rc::clone(&close);
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let Some(popover) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let own_surface =
                controller.current_event().and_then(|event| event.surface()) == popover.surface();
            if key == gdk::Key::Escape && modifiers.is_empty() && own_surface {
                close_for_keys(&popover);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        popover.add_controller(keys);
        let weak = popover.downgrade();
        let close_for_cancel = Rc::clone(&close);
        cancel.connect_clicked(move |_| {
            if let Some(popover) = weak.upgrade() {
                close_for_cancel(&popover);
            }
        });

        let weak = popover.downgrade();
        let input_entry = entry.clone();
        let mode_focus = if initial_null {
            Some(null.clone())
        } else {
            omit.clone()
        };
        apply.connect_clicked(move |_| {
            let Some(popover) = weak.upgrade().filter(|popover| popover.is_mapped()) else {
                return;
            };
            let text = text_buffer.as_ref().map_or_else(
                || input_entry.text().to_string(),
                |buffer| {
                    buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), true)
                        .to_string()
                },
            );
            let value = if null.is_active() {
                FullValue::Null
            } else if omit.as_ref().is_some_and(CheckButtonExt::is_active) {
                FullValue::Default
            } else {
                FullValue::Text(text)
            };
            match apply_value(value) {
                Ok(()) => close(&popover),
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
        (popover, move || {
            if input.is_sensitive() {
                if let Some(view) = text_view {
                    view.grab_focus();
                } else {
                    entry.grab_focus_without_selecting();
                    entry.set_position(-1);
                }
            } else if let Some(mode) = mode_focus {
                mode.grab_focus();
            }
        })
    }
}

fn message_label(class: &str) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.add_css_class("caption");
    label.add_css_class(class);
    label.set_visible(false);
    label
}
