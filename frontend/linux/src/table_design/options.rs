//! Native table options and original engine definitions.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::mem::size_of;
use std::rc::Rc;

use gtk::prelude::*;

use super::accessible_box;
use super::constraints::bind_accessible;
use super::draft::{Draft, DraftError};
use super::properties::{property_label, property_value};
use crate::{l10n, layout};

const MAX_COMMENT_CHARS: usize = 2048;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Options(BTreeMap<String, String>);

pub(super) enum OptionEdit {
    Comment(String),
}

impl Options {
    pub(super) fn from_snapshot(
        snapshot: &crate::proto::services::v1::ReadSnapshotResponse,
    ) -> Self {
        Self(snapshot.options.clone().into_iter().collect())
    }

    pub(super) fn bytes(&self, capacity: bool) -> usize {
        self.0
            .iter()
            .map(|(key, value)| {
                if capacity {
                    key.capacity() + value.capacity() + 4 * size_of::<String>()
                } else {
                    key.len() + value.len()
                }
            })
            .sum()
    }

    pub(super) fn edit(&mut self, edit: OptionEdit, draft: &Draft) -> Result<(), DraftError> {
        match edit {
            OptionEdit::Comment(value) => {
                if draft.read_only()
                    || !draft.coverage_available("options")
                    || !draft.structure_capability("option.comment")
                {
                    return Err(DraftError::ReadOnly);
                }
                if value.contains('\0') || value.chars().count() > MAX_COMMENT_CHARS {
                    return Err(DraftError::Invalid);
                }
                if !value.is_empty() || self.0.contains_key("comment") {
                    self.0.insert("comment".into(), value);
                }
                Ok(())
            }
        }
    }
}

type EditOption = dyn Fn(OptionEdit) -> Result<bool, DraftError>;

pub(super) struct OptionsPage(Rc<Inner>);

struct Inner {
    root: gtk::Box,
    form: gtk::Box,
    clamp: adw::Clamp,
    basic: gtk::Grid,
    native: gtk::Grid,
    status: gtk::Label,
    comment_title: gtk::Label,
    comment: gtk::Entry,
    error: gtk::Label,
    original_comment: RefCell<String>,
    syncing: Cell<bool>,
    pending: Cell<bool>,
    native_group: gtk::Expander,
    definition_scroll: gtk::ScrolledWindow,
    definition_text: gtk::TextBuffer,
    edit: Box<EditOption>,
    pending_changed: Box<dyn Fn()>,
}

impl OptionsPage {
    pub(super) fn new(
        edit: impl Fn(OptionEdit) -> Result<bool, DraftError> + 'static,
        pending_changed: impl Fn() + 'static,
    ) -> Self {
        let root = accessible_box(
            gtk::Orientation::Vertical,
            gtk::AccessibleRole::Group,
            "table_design.options",
        );
        let form = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // A focus target for finishing the entry's native edit before draft Undo.
        form.set_focusable(true);
        bind_accessible(&form, "table_design.options");
        let clamp = adw::Clamp::builder()
            .halign(gtk::Align::Start)
            .child(&form)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        root.append(&scroll);

        let title = property_value(l10n::t("table_design.options_basic"));
        title.set_selectable(false);
        title.add_css_class("heading");
        form.append(&title);
        let status = property_label("");
        status.add_css_class("design-property-note");
        form.append(&status);
        let basic = gtk::Grid::new();
        form.append(&basic);
        let comment_title = property_label(l10n::t("table_design.table_comment"));
        let comment = gtk::Entry::builder().width_chars(1).hexpand(true).build();
        comment.add_css_class("design-property-entry");
        bind_accessible(&comment, "table_design.table_comment");
        comment.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
            comment_title.upcast_ref()
        ])]);
        let error = property_label("");
        error.add_css_class("error");
        error.set_visible(false);
        form.append(&error);

        let native_group = gtk::Expander::new(Some(l10n::t("table_design.options_native_group")));
        let disclosure = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let native = gtk::Grid::new();
        disclosure.append(&native);
        let definition_text = gtk::TextBuffer::new(None);
        let view = gtk::TextView::builder()
            .buffer(&definition_text)
            .monospace(true)
            .editable(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .build();
        bind_accessible(&view, "table_design.table_native_definition");
        let definition_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&view)
            .build();
        disclosure.append(&definition_scroll);
        native_group.set_child(Some(&disclosure));
        form.append(&native_group);

        let inner = Rc::new(Inner {
            root,
            form,
            clamp,
            basic,
            native,
            status,
            comment_title,
            comment,
            error,
            original_comment: RefCell::new(String::new()),
            syncing: Cell::new(false),
            pending: Cell::new(false),
            native_group,
            definition_scroll,
            definition_text,
            edit: Box::new(edit),
            pending_changed: Box::new(pending_changed),
        });
        inner.connect();
        Self(inner)
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    pub(super) fn apply_metrics(&self, metrics: &layout::Metrics) {
        let ui = &self.0;
        let padding = metrics.design_property_padding;
        ui.form.set_margin_top(padding);
        ui.form.set_margin_bottom(padding);
        ui.form.set_margin_end(padding);
        ui.form.set_margin_start(padding);
        ui.form.set_spacing(metrics.design_section_gap);
        ui.clamp.set_maximum_size(metrics.design_options_form_max);
        ui.clamp
            .set_tightening_threshold(metrics.design_options_form_max);
        ui.comment_title
            .set_width_request(metrics.design_property_label_width);
        for grid in [&ui.basic, &ui.native] {
            grid.set_row_spacing(metrics.design_property_row_gap as u32);
            grid.set_column_spacing(metrics.design_property_col_gap as u32);
        }
        ui.definition_scroll
            .set_max_content_height(metrics.query_menu_max_height);
    }

    pub(super) fn has_pending_edit(&self) -> bool {
        self.0.pending.get()
    }

    pub(super) fn commit_pending(&self) -> bool {
        self.0.commit()
    }

    pub(super) fn render(&self, draft: &Draft, frozen: bool) {
        let ui = &self.0;
        let properties = &draft.options().0;
        let supported = draft.structure_capability("option.comment");
        let uncovered = !draft.coverage_available("options");
        let reason = if frozen || draft.read_only() {
            Some(l10n::t("table_design.read_only"))
        } else if uncovered {
            Some(l10n::t("table_design.partial_options"))
        } else {
            None
        };
        let comment = properties.get("comment");
        let can_present_editor = supported
            && (comment.is_some() || !uncovered)
            && comment.is_none_or(|value| !value.contains('\0'));
        ui.comment.set_editable(reason.is_none());
        ui.comment.set_tooltip_text(reason);
        if !ui.pending.get() {
            ui.sync_comment(comment.map_or("", String::as_str));
        }
        let keys = [
            "engine",
            "character_set",
            "collation",
            "row_format",
            "comment",
        ];
        let width = layout::metrics().design_property_label_width;
        // Keep the editor and its parentage intact when draft changes are projected.
        clear_rows(
            &ui.basic,
            &[ui.comment.upcast_ref(), ui.comment_title.upcast_ref()],
        );
        let mut basics = 0;
        for key in keys
            .into_iter()
            .filter(|key| *key != "comment" || !can_present_editor)
        {
            if let Some(value) = properties.get(key) {
                add_row(&ui.basic, basics, width, key, value);
                basics += 1;
            }
        }
        if can_present_editor && ui.comment.parent().is_none() {
            ui.basic.attach(&ui.comment_title, 0, basics, 1, 1);
            ui.basic.attach(&ui.comment, 1, basics, 1, 1);
        }
        ui.comment.set_visible(can_present_editor);
        ui.comment_title.set_visible(can_present_editor);
        ui.status.set_label(l10n::t(if uncovered {
            "table_design.partial_options"
        } else {
            "table_design.options_empty"
        }));
        ui.status
            .set_visible(uncovered || (properties.is_empty() && !can_present_editor));

        clear_rows(&ui.native, &[]);
        let mut attributes = 0;
        for (key, value) in properties
            .iter()
            .filter(|(key, _)| !keys.contains(&key.as_str()))
        {
            add_row(&ui.native, attributes, width, key, value);
            attributes += 1;
        }
        ui.native.set_visible(attributes != 0);
        let raw = draft
            .snapshot()
            .and_then(|snapshot| snapshot.native_definition.as_deref());
        ui.native_group
            .set_visible(attributes != 0 || raw.is_some());
        ui.definition_scroll.set_visible(raw.is_some());
        let raw = raw.unwrap_or_default();
        if ui
            .definition_text
            .text(
                &ui.definition_text.start_iter(),
                &ui.definition_text.end_iter(),
                true,
            )
            .as_str()
            != raw
        {
            ui.definition_text.set_text(raw);
        }
    }
}

impl Inner {
    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.comment.connect_changed(move |entry| {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.syncing.get()) {
                let changed = entry.text().as_str() != ui.original_comment.borrow().as_str();
                ui.set_pending(changed);
                if !changed {
                    ui.error.set_visible(false);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.comment.connect_activate(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.commit()) {
                ui.form.grab_focus();
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.commit();
            }
        });
        self.comment.add_controller(focus);
    }

    fn set_pending(&self, pending: bool) {
        if self.pending.replace(pending) != pending {
            (self.pending_changed)();
        }
    }

    fn sync_comment(&self, value: &str) {
        if self.original_comment.borrow().as_str() == value && self.comment.text().as_str() == value
        {
            return;
        }
        self.syncing.set(true);
        self.comment.set_max_length(0);
        self.comment.set_text(value);
        if value.chars().count() <= MAX_COMMENT_CHARS {
            self.comment.set_max_length(MAX_COMMENT_CHARS as i32);
        }
        self.original_comment.replace(value.to_owned());
        self.syncing.set(false);
    }

    fn commit(&self) -> bool {
        if !self.pending.get() {
            return true;
        }
        if !self.comment.is_editable() {
            return false;
        }
        let text = self.comment.text().to_string();
        match (self.edit)(OptionEdit::Comment(text.clone())) {
            Ok(_) => {
                self.original_comment.replace(text);
                self.error.set_visible(false);
                self.set_pending(false);
                true
            }
            Err(error) => {
                self.error.set_label(error.message());
                self.error.set_visible(true);
                false
            }
        }
    }
}

fn clear_rows(grid: &gtk::Grid, keep: &[&gtk::Widget]) {
    let mut next = grid.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        if !keep.contains(&&child) {
            grid.remove(&child);
        }
    }
}

fn add_row(grid: &gtk::Grid, row: i32, width: i32, key: &str, value: &str) {
    let [name, value] = option_row(key, value);
    let title = property_label(name);
    title.set_width_request(width);
    grid.attach(&title, 0, row, 1, 1);
    let value = property_value(value);
    value.set_hexpand(true);
    grid.attach(&value, 1, row, 1, 1);
}

fn option_row<'a>(key: &'a str, value: &'a str) -> [&'a str; 2] {
    let label = match key {
        "engine" => l10n::t("table_design.table_engine"),
        "character_set" => l10n::t("table_design.field_charset"),
        "collation" => l10n::t("table_design.field_collation"),
        "comment" => l10n::t("table_design.table_comment"),
        "row_format" => l10n::t("table_design.row_format"),
        "create_options" => l10n::t("table_design.create_options"),
        "sqlite.object_type" => l10n::t("table_design.object_type"),
        "sqlite.strict" => "STRICT",
        "sqlite.without_rowid" => "WITHOUT ROWID",
        _ => key,
    };
    let value = match (key, value) {
        ("sqlite.strict" | "sqlite.without_rowid", "true") => l10n::t("table_design.yes"),
        ("sqlite.strict" | "sqlite.without_rowid", "false") => l10n::t("table_design.no"),
        (_, "") => l10n::t("table_design.option_empty_value"),
        _ => value,
    };
    [label, value]
}
