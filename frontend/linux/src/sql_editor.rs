//! Native SQL text editing shared by query, view definition and read-only consumers.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use sourceview5::prelude::*;

use crate::{
    l10n,
    layout::{Gap, Metrics, current_tier, gap},
};

pub(crate) mod completion;
mod format;
mod panel;
mod scheme;

const INDENT_WIDTH: u32 = 4;
pub(crate) const FIND_ACTION: &str = "sql-editor.find";

thread_local! {
    static SQL_LANGUAGES: sourceview5::LanguageManager = {
        // Resource URI support arrived in 5.4. Older supported builds use
        // their installed languages, with the existing generic SQL fallback.
        if sourceview5::check_version(5, 4, 0) && scheme::resources_registered() {
            let manager = sourceview5::LanguageManager::new();
            let default_paths = manager.search_path();
            let mut paths = vec!["resource:///io/sqarvo/sql-editor/languages"];
            paths.extend(default_paths.iter().map(|path| path.as_str()));
            manager.set_search_path(&paths);
            manager
        } else {
            sourceview5::LanguageManager::default()
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tabs.query.editor.status — switching sessions updates the reported SQL dialect.
    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn sql_dialect_status_tracks_the_bound_driver() {
        adw::init().expect("isolated GTK display");
        let editor = SqlEditor::new(EditorMode::Query);
        for (driver, label) in [
            ("mysql", "MySQL"),
            ("postgresql", "PostgreSQL"),
            ("sqlserver", "SQL Server"),
            ("sqlite", "SQLite"),
        ] {
            editor.set_dialect(Some(driver));
            assert_eq!(editor.dialect.label(), label);
            assert_eq!(editor.dialect_id(), driver);
        }
        editor.set_dialect(None);
        assert_eq!(
            editor.dialect.label(),
            l10n::t("tabs.query_editor_dialect_generic")
        );
    }
}

/// Capabilities for query, view definition and read-only editors.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditorMode {
    Query,
    View,
    ReadOnly,
}

impl EditorMode {
    fn editable(self) -> bool {
        matches!(self, Self::Query | Self::View)
    }
}

/// A self-contained GTK editor with its own text buffer, native history and local options.
pub(crate) struct SqlEditor {
    root: gtk::Box,
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    scroll: gtk::ScrolledWindow,
    status: gtk::Box,
    status_details: gtk::Box,
    panel: Rc<panel::Panel>,
    formatter: Rc<format::FormatState>,
    dialect: gtk::Label,
    driver: RefCell<Option<String>>,
    options: gtk::MenuButton,
    programmatic_load: Rc<Cell<bool>>,
    preediting: Rc<Cell<bool>>,
    requires_space_after_comment: Rc<Cell<bool>>,
    plan_preview: bool,
}

impl SqlEditor {
    pub(crate) fn new(mode: EditorMode) -> Self {
        Self::with_presentation(mode, false)
    }

    /// Use the shared read-only editor with the structure plan's local status row.
    pub(crate) fn new_plan_preview() -> Self {
        Self::with_presentation(EditorMode::ReadOnly, true)
    }

    /// Keep the Inspector's existing compact text presentation around the shared buffer.
    pub(crate) fn new_ddl_panel() -> Self {
        let editor = Self::new(EditorMode::ReadOnly);
        editor.status.set_visible(false);
        editor.scroll.set_overlay_scrolling(false);
        editor.view.set_cursor_visible(false);
        editor.view.set_highlight_current_line(false);
        editor.view.set_show_line_numbers(false);
        editor.view.set_monospace(false);
        editor.view.remove_css_class("sqarvo-sql-editor");
        editor.view.add_css_class("sqarvo-panel-text");
        editor.view.set_top_margin(gap(Gap::Md));
        editor.view.set_bottom_margin(gap(Gap::Md));
        editor.view.set_left_margin(gap(Gap::None));
        editor.view.set_right_margin(gap(Gap::Lg));
        editor.set_dialect(None);
        editor.buffer.set_highlight_matching_brackets(false);
        editor
            .view()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "view_design.native_definition",
            ))]);
        editor
    }

    fn with_presentation(mode: EditorMode, plan_preview: bool) -> Self {
        let editable = mode.editable();
        let buffer = sourceview5::Buffer::new(None::<&gtk::TextTagTable>);
        buffer.set_highlight_syntax(true);
        buffer.set_highlight_matching_brackets(true);
        buffer.set_enable_undo(editable);
        let programmatic_load = Rc::new(Cell::new(false));
        let view = sourceview5::View::with_buffer(&buffer);
        view.set_editable(editable);
        if mode != EditorMode::Query {
            protect_read_only(&view, &buffer, &programmatic_load);
        }
        view.set_accepts_tab(editable);
        view.set_auto_indent(editable);
        view.set_indent_on_tab(editable);
        view.set_insert_spaces_instead_of_tabs(true);
        view.set_tab_width(INDENT_WIDTH);
        view.set_indent_width(INDENT_WIDTH as i32);
        view.set_highlight_current_line(true);
        view.set_show_line_numbers(true);
        view.set_monospace(true);
        view.set_wrap_mode(gtk::WrapMode::None);
        view.add_css_class("sqarvo-sql-editor");
        // SourceView adds a case-conversion submenu. Preserve the existing editing menu
        // so its native actions and the query page's optional execution item keep their order.
        view.set_extra_menu(None::<&gio::MenuModel>);
        view.upcast_ref::<gtk::TextView>()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "tabs.query_editor_a11y",
            ))]);

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&view)
            .build();
        let preediting = Rc::new(Cell::new(false));
        let requires_space_after_comment = Rc::new(Cell::new(false));
        let panel = panel::Panel::new(&view, &buffer);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&scroll));
        overlay.add_overlay(&panel.container);
        panel.bind_keys(&overlay, preediting.clone());
        let formatter = Rc::new(format::FormatState::default());
        let options = editor_options(mode, &view, &formatter, &panel);
        if editable {
            view.connect_preedit_changed({
                let preediting = preediting.clone();
                move |_, text| preediting.set(!text.is_empty())
            });
        }
        if !plan_preview {
            connect_editor_keys(
                &scroll,
                &view,
                &options,
                &preediting,
                &requires_space_after_comment,
            );
        }

        let status = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Group)
            .vexpand(false)
            .build();
        status.add_css_class("sqarvo-sql-editor-status");
        status.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.query_editor_status",
        ))]);
        let show_read_only_status = !editable && !plan_preview;
        let metadata_alignment = if show_read_only_status {
            gtk::Align::BaselineCenter
        } else {
            gtk::Align::Fill
        };
        if show_read_only_status {
            let read_only = gtk::Label::new(Some(l10n::t("tabs.query_editor_read_only")));
            read_only.set_valign(metadata_alignment);
            status.append(&read_only);
        }
        let dialect = gtk::Label::new(None);
        dialect.set_valign(metadata_alignment);
        if plan_preview {
            dialect.set_wrap(true);
            dialect.set_wrap_mode(pango::WrapMode::WordChar);
        } else {
            dialect.set_ellipsize(pango::EllipsizeMode::End);
        }
        status.append(&dialect);

        if plan_preview {
            status.add_css_class("schema-dialog-sql-status");
            status.append(&gtk::Label::new(Some(l10n::t(
                "tabs.query_editor_read_only",
            ))));
        } else {
            let position = gtk::Label::new(None);
            position.set_valign(metadata_alignment);
            connect_caret_status(&buffer, &position);
            status.append(&position);
        }

        let status_details = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        status_details.set_hexpand(true);
        status_details.set_halign(gtk::Align::End);
        // The nested group exports the same text baseline as the labels on the left.
        status_details.set_valign(if show_read_only_status {
            metadata_alignment
        } else {
            gtk::Align::Center
        });
        let charset = sourceview5::Encoding::utf8().charset();
        let encoding_description = l10n::tf(
            "tabs.query_editor_encoding",
            &[("encoding", charset.to_string())],
        );
        let encoding = gtk::Label::new(Some(&charset));
        encoding.set_valign(metadata_alignment);
        encoding.set_tooltip_text(Some(&encoding_description));
        if !plan_preview {
            let indentation = l10n::tf(
                "tabs.query_editor_spaces",
                &[("width", INDENT_WIDTH.to_string())],
            );
            let indent = gtk::Label::new(Some(&indentation));
            indent.set_valign(metadata_alignment);
            indent.set_ellipsize(pango::EllipsizeMode::End);
            indent.set_tooltip_text(Some(&indentation));
            status_details.append(&indent);
        }
        status_details.append(&encoding);
        status.append(&status_details);
        if !plan_preview && mode != EditorMode::Query {
            status.append(&options);
        }

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&overlay);
        root.append(&status);

        scheme::bind(&adw::StyleManager::default(), &buffer);

        let editor = Self {
            root,
            view,
            buffer,
            scroll,
            status,
            status_details,
            panel,
            formatter,
            dialect,
            driver: RefCell::new(None),
            options,
            programmatic_load,
            preediting,
            requires_space_after_comment,
            plan_preview,
        };
        editor.set_dialect(None);
        editor.reapply_metrics();
        editor
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Base text view for the query page's existing focus and menu wiring.
    pub(crate) fn view(&self) -> &gtk::TextView {
        self.source_view().upcast_ref()
    }

    pub(crate) fn source_view(&self) -> &sourceview5::View {
        &self.view
    }

    pub(crate) fn buffer(&self) -> &sourceview5::Buffer {
        &self.buffer
    }

    pub(crate) fn scroll(&self) -> &gtk::ScrolledWindow {
        &self.scroll
    }

    /// Replace the document through GTK's irreversible loading path, including in ReadOnly mode.
    pub(crate) fn set_sql(&self, sql: &str) {
        let previous = self.programmatic_load.replace(true);
        self.buffer.set_text(sql);
        self.programmatic_load.set(previous);
    }

    /// Display the confirmed driver independently of the installed highlighter's capability.
    pub(crate) fn set_dialect(&self, driver: Option<&str>) {
        self.formatter.dialect(driver);
        self.driver.replace(driver.map(str::to_owned));
        let (name, language_ids) = match driver {
            None => (l10n::t("tabs.query_editor_dialect_generic"), &[][..]),
            Some("sqlite") => (l10n::t("tabs.query_editor_dialect_sqlite"), &["sqlite"][..]),
            Some("mariadb") => (
                l10n::t("tabs.query_editor_dialect_mariadb"),
                &["mariadb", "mysql"][..],
            ),
            Some("mysql") => (
                l10n::t("tabs.query_editor_dialect_mysql"),
                &["mysql", "sqarvo-mysql"][..],
            ),
            Some("postgresql") => (
                l10n::t("tabs.query_editor_dialect_postgresql"),
                &["postgresql", "sqarvo-postgresql"][..],
            ),
            Some("sqlserver") => (
                l10n::t("tabs.query_editor_dialect_sqlserver"),
                &["tsql", "sqarvo-sqlserver"][..],
            ),
            Some(driver) => (driver, &[][..]),
        };
        self.requires_space_after_comment
            .set(matches!(driver, Some("mariadb" | "mysql")));
        self.dialect.set_label(name);
        let (language, generic) = SQL_LANGUAGES.with(|manager| {
            let dialect_language = language_ids.iter().find_map(|id| manager.language(id));
            let generic = dialect_language.is_none();
            (
                dialect_language.or_else(|| manager.language("sql")),
                generic,
            )
        });
        self.buffer.set_language(language.as_ref());

        let description = if language.is_none() {
            Some(l10n::t("tabs.query_editor_no_highlighting"))
        } else if generic && driver.is_some() {
            Some(l10n::t("tabs.query_editor_generic_highlighting"))
        } else {
            None
        };
        self.dialect.set_tooltip_text(description);
        if let Some(description) = description {
            self.dialect
                .update_property(&[gtk::accessible::Property::Description(description)]);
        } else {
            self.dialect
                .reset_property(gtk::AccessibleProperty::Description);
        }
    }

    pub(crate) fn bind_analysis_context(
        &self,
        current: impl Fn() -> Option<String> + 'static,
    ) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.formatter.set_context(current);
        self.formatter.gate.clone()
    }

    pub(crate) fn dialect_id(&self) -> String {
        self.driver
            .borrow()
            .as_deref()
            .unwrap_or("generic")
            .to_owned()
    }

    /// Reapply widget spacing after a density change. The global stylesheet owns the font sizes.
    pub(crate) fn reapply_metrics(&self) {
        self.view.set_left_margin(gap(Gap::Md));
        self.view.set_right_margin(gap(Gap::Md));
        self.view.set_top_margin(gap(Gap::Sm));
        self.view.set_bottom_margin(gap(Gap::Sm));
        let metrics = Metrics::for_tier(current_tier());
        self.status.set_size_request(
            -1,
            if self.plan_preview {
                metrics.schema_dialog_sql_status_height
            } else {
                metrics.query_editor_status_height
            },
        );
        self.status.set_margin_start(gap(Gap::Md));
        self.status.set_margin_end(gap(Gap::Md));
        self.status.set_spacing(gap(Gap::Sm));
        self.status_details.set_spacing(gap(Gap::Sm));
    }

    pub(crate) fn connect_preview_toolbar(&self, find: &gtk::Button, copy: &gtk::Button) {
        self.connect_toolbar_panel(find, panel::Mode::Find);
        let view = self.view.downgrade();
        copy.connect_clicked(move |_| {
            let Some(view) = view.upgrade() else {
                return;
            };
            let buffer = view.buffer();
            let (start, end) = buffer.selection_bounds().unwrap_or_else(|| buffer.bounds());
            view.clipboard().set_text(&buffer.text(&start, &end, true));
        });
    }

    pub(crate) fn qa_panel_dimensions(&self) -> String {
        self.panel.qa_dimensions()
    }

    pub(crate) fn is_preediting(&self) -> bool {
        self.view.has_focus() && self.preediting.get()
    }

    /// Query mode exposes its existing editor options in the workspace toolbar.
    pub(crate) fn toolbar_options(&self) -> (&gtk::MenuButton, gtk::Box) {
        let controls = self
            .options
            .popover()
            .and_then(|menu| menu.child())
            .and_downcast::<gtk::Box>()
            .expect("editor options own a box");
        (&self.options, controls)
    }

    pub(crate) fn connect_toolbar_edit(&self, [undo, redo, format, find]: [&gtk::Button; 4]) {
        for (button, redo) in [(undo, false), (redo, true)] {
            let update = |buffer: &gtk::TextBuffer, button: &gtk::Button, redo| {
                let (available, label, empty) = if redo {
                    (
                        buffer.can_redo(),
                        "tabs.query_edit_redo",
                        "tabs.query_edit_redo_empty",
                    )
                } else {
                    (
                        buffer.can_undo(),
                        "tabs.query_edit_undo",
                        "tabs.query_edit_undo_empty",
                    )
                };
                button.set_sensitive(available);
                button.set_tooltip_text(Some(l10n::t(if available { label } else { empty })));
            };
            update(self.buffer.upcast_ref(), button, redo);
            let weak = button.downgrade();
            let refresh = move |buffer: &sourceview5::Buffer| {
                if let Some(button) = weak.upgrade() {
                    update(buffer.upcast_ref(), &button, redo);
                }
            };
            if redo {
                self.buffer.connect_can_redo_notify(refresh);
            } else {
                self.buffer.connect_can_undo_notify(refresh);
            }
            let view = self.view.downgrade();
            let options = self.options.downgrade();
            button.connect_clicked(move |_| {
                let Some(view) = view.upgrade().filter(|view| view.is_editable()) else {
                    return;
                };
                if let Some(options) = options.upgrade() {
                    options.popdown();
                }
                let buffer = view.buffer();
                if redo && buffer.can_redo() {
                    buffer.redo();
                } else if !redo && buffer.can_undo() {
                    buffer.undo();
                }
                view.grab_focus();
            });
        }
        self.connect_format(format);
        self.connect_toolbar_panel(find, panel::Mode::Find);
    }

    pub(crate) fn connect_format(&self, button: &gtk::Button) {
        self.formatter
            .install(button, &self.options, &self.view, &self.panel);
    }

    pub(crate) fn connect_toolbar_more(
        &self,
        replace: &gtk::Button,
        go_to: &gtk::Button,
        comment: &gtk::Button,
    ) {
        self.connect_toolbar_panel(replace, panel::Mode::Replace);
        self.connect_toolbar_panel(go_to, panel::Mode::Line);
        let view = self.view.downgrade();
        let options = self.options.downgrade();
        let requires_space = self.requires_space_after_comment.clone();
        comment.connect_clicked(move |_| {
            let Some(view) = view.upgrade().filter(|view| view.is_editable()) else {
                return;
            };
            if let Some(options) = options.upgrade() {
                options.popdown();
            }
            toggle_line_comments(&view.buffer(), requires_space.get());
            view.grab_focus();
        });
    }

    fn connect_toolbar_panel(&self, button: &gtk::Button, mode: panel::Mode) {
        let panel = Rc::downgrade(&self.panel);
        let options = self.options.downgrade();
        button.connect_clicked(move |_| {
            if let Some(options) = options.upgrade() {
                options.popdown();
            }
            if let Some(panel) = panel.upgrade() {
                panel.show(mode);
            }
        });
    }

    pub(crate) fn status_height(&self) -> i32 {
        self.status
            .compute_bounds(&self.root)
            .map_or(0, |bounds| bounds.height().round() as i32)
    }

    pub(crate) fn dismiss_unfocused_panel(&self) -> bool {
        self.panel.dismiss_unfocused()
    }

    /// Give a composing IME or an open local menu first use of the page's shortcut keys.
    pub(crate) fn owns_transient_input(&self) -> bool {
        if self.panel.container.is_visible()
            || self.is_preediting()
            || self.options.popover().is_some_and(|menu| menu.is_mapped())
        {
            return true;
        }
        view_has_popup(&self.view)
    }
}

fn view_has_popup(view: &sourceview5::View) -> bool {
    let mut child = view.first_child();
    while let Some(widget) = child {
        if widget.is::<gtk::Popover>() && widget.is_mapped() {
            return true;
        }
        child = widget.next_sibling();
    }
    false
}

fn protect_read_only(
    view: &sourceview5::View,
    buffer: &sourceview5::Buffer,
    programmatic_load: &Rc<Cell<bool>>,
) {
    // editable=false controls ordinary GTK input and menu availability. Guard the buffer too
    // so any other path, such as a platform's accessible editing API, cannot edit the document.
    for signal in [
        "insert-text",
        "delete-range",
        "insert-paintable",
        "insert-child-anchor",
    ] {
        let view = view.downgrade();
        let programmatic_load = programmatic_load.clone();
        buffer.connect_local(signal, false, move |values| {
            if !programmatic_load.get()
                && !view.upgrade().is_some_and(|view| view.is_editable())
                && let Ok(buffer) = values[0].get::<sourceview5::Buffer>()
            {
                buffer.stop_signal_emission_by_name(signal);
            }
            None
        });
    }
}

fn editor_options(
    mode: EditorMode,
    view: &sourceview5::View,
    formatter: &Rc<format::FormatState>,
    panel: &Rc<panel::Panel>,
) -> gtk::MenuButton {
    let wrap = gtk::CheckButton::with_label(l10n::t("tabs.query_editor_wrap"));
    wrap.set_active(view.wrap_mode() != gtk::WrapMode::None);
    let weak_view = view.downgrade();
    wrap.connect_toggled(move |control| {
        let Some(view) = weak_view.upgrade() else {
            return;
        };
        view.set_wrap_mode(if control.is_active() {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        });
    });
    let line_numbers = gtk::CheckButton::with_label(l10n::t("tabs.query_editor_line_numbers"));
    line_numbers.set_active(view.shows_line_numbers());
    let weak_view = view.downgrade();
    line_numbers.connect_toggled(move |control| {
        if let Some(view) = weak_view.upgrade() {
            view.set_show_line_numbers(control.is_active());
        }
    });

    // Use real check buttons so GTK exposes both the label and checked state to AT-SPI.
    let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
    if mode == EditorMode::Query {
        wrap.add_css_class("table-tool-check");
        line_numbers.add_css_class("table-tool-check");
    }
    controls.append(&wrap);
    controls.append(&line_numbers);
    let popover = gtk::Popover::new();
    popover.set_child(Some(&controls));
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .popover(&popover)
        .build();
    button.add_css_class("flat");
    let label = l10n::t(if mode == EditorMode::Query {
        "tabs.query_more_edit"
    } else {
        "tabs.query_editor_options"
    });
    button.set_tooltip_text(Some(label));
    button.update_property(&[
        gtk::accessible::Property::Label(label),
        gtk::accessible::Property::KeyShortcuts("F6"),
    ]);
    if view.is_editable() && mode != EditorMode::Query {
        let format = gtk::Button::with_label(l10n::t("tabs.assist_format"));
        view.bind_property("editable", &format, "visible")
            .sync_create()
            .build();
        controls.append(&format);
        formatter.install(&format, &button, view, panel);
    }
    button
}

fn connect_caret_status(buffer: &sourceview5::Buffer, label: &gtk::Label) {
    fn update(label: &gtk::Label, line: i32, column: i32) {
        label.set_label(&l10n::tf(
            "tabs.query_editor_position",
            &[("line", line.to_string()), ("column", column.to_string())],
        ));
    }

    update(label, 1, 1);
    let last = Cell::new((1, 1));
    let weak_label = label.downgrade();
    buffer.connect_cursor_position_notify(move |buffer| {
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        let next = (caret.line() + 1, caret.line_offset() + 1);
        if next != last.replace(next)
            && let Some(label) = weak_label.upgrade()
        {
            update(&label, next.0, next.1);
        }
    });
}

fn connect_editor_keys(
    scroll: &gtk::ScrolledWindow,
    view: &sourceview5::View,
    options: &gtk::MenuButton,
    preediting: &Rc<Cell<bool>>,
    requires_space_after_comment: &Rc<Cell<bool>>,
) {
    let keys = gtk::EventControllerKey::new();
    // GtkSourceView has its own Capture controller on the TextView. Run this on the
    // parent so a selected Tab or Shift+Tab uses the same range regardless of its direction.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_view = view.downgrade();
    let weak_options = options.downgrade();
    let preediting = preediting.clone();
    let requires_space_after_comment = requires_space_after_comment.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(view) = weak_view.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if preediting.get() || !view.has_focus() || view_has_popup(&view) {
            return glib::Propagation::Proceed;
        }

        let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
        if modifiers.is_empty()
            && key == gdk::Key::F6
            && weak_options
                .upgrade()
                .is_some_and(|options| options.grab_focus())
        {
            return glib::Propagation::Stop;
        }
        if !view.is_editable() {
            return glib::Propagation::Proceed;
        }
        let buffer = view.buffer();
        if modifiers == gdk::ModifierType::CONTROL_MASK && key == gdk::Key::slash {
            toggle_line_comments(&buffer, requires_space_after_comment.get());
            return glib::Propagation::Stop;
        }
        if matches!(
            key,
            gdk::Key::Tab | gdk::Key::KP_Tab | gdk::Key::ISO_Left_Tab
        ) {
            if modifiers == gdk::ModifierType::SHIFT_MASK
                || (modifiers.is_empty() && key == gdk::Key::ISO_Left_Tab)
            {
                let (mut start, mut end) = selection_or_caret(&buffer);
                view.unindent_lines(&mut start, &mut end);
                return glib::Propagation::Stop;
            }
            if modifiers.is_empty()
                && let Some((mut start, mut end)) = buffer.selection_bounds()
            {
                view.indent_lines(&mut start, &mut end);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    scroll.add_controller(keys);
}

fn selection_or_caret(buffer: &gtk::TextBuffer) -> (gtk::TextIter, gtk::TextIter) {
    buffer.selection_bounds().unwrap_or_else(|| {
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        (caret, caret)
    })
}

fn toggle_line_comments(buffer: &gtk::TextBuffer, requires_space: bool) {
    let (start, end) = selection_or_caret(buffer);
    let first = start.line();
    let mut last = end.line();
    if last > first && end.starts_line() {
        last -= 1;
    }

    let indentation_end = |line| {
        let mut iter = buffer.iter_at_line(line)?;
        while matches!(iter.char(), ' ' | '\t') && iter.forward_char() {}
        (first == last || !iter.ends_line()).then_some(iter)
    };
    let comment_end = |start: gtk::TextIter| {
        let mut end = start;
        if end.char() != '-' || !end.forward_char() || end.char() != '-' {
            return None;
        }
        end.forward_char();
        if requires_space && !end.ends_line() && !end.char().is_ascii_whitespace() {
            return None;
        }
        if end.char() == ' ' {
            end.forward_char();
        }
        Some(end)
    };
    let remove = (first..=last)
        .filter_map(indentation_end)
        .all(|start| comment_end(start).is_some());

    buffer.begin_user_action();
    for mut start in (first..=last).filter_map(indentation_end) {
        if remove {
            if let Some(mut end) = comment_end(start) {
                buffer.delete(&mut start, &mut end);
            }
        } else {
            buffer.insert(&mut start, "-- ");
        }
    }
    buffer.end_user_action();
}
