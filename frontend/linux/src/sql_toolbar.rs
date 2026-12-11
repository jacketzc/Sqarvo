//! Native workbench controls and responsive placement for SQL actions.

use std::rc::Rc;

use gtk::prelude::*;

use crate::layout::Gap;
use crate::{icons, l10n, layout, sql_editor::SqlEditor};

/// The requested source scope. The query page resolves and guards every scope.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecuteScope {
    Smart,
    All,
    Selection,
    Current,
}

impl ExecuteScope {
    const ENTRIES: [(Self, &str); 4] = [
        (Self::Smart, "tabs.query_scope_smart"),
        (Self::All, "tabs.query_scope_full"),
        (Self::Selection, "tabs.query_scope_selection"),
        (Self::Current, "tabs.query_scope_current"),
    ];

    fn shortcut(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Smart => Some(("<Control>Return", "Ctrl+Enter")),
            Self::Current => Some(("<Control><Shift>Return", "Ctrl+Shift+Enter")),
            Self::All | Self::Selection => None,
        }
    }
}

/// The visible layout and its next available command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutMode {
    Split,
    Editor,
    Results,
}

impl LayoutMode {
    pub(crate) fn next(self, results_available: bool) -> Self {
        match self {
            Self::Split => Self::Editor,
            Self::Editor if results_available => Self::Results,
            Self::Editor | Self::Results => Self::Split,
        }
    }

    fn command_key(self) -> &'static str {
        match self {
            Self::Split => "tabs.query_layout_restore",
            Self::Editor => "tabs.query_layout_focus_editor",
            Self::Results => "tabs.query_layout_focus_results",
        }
    }

    fn icons(self) -> [&'static str; 3] {
        match self {
            Self::Split => icons::QUERY_LAYOUT_SPLIT,
            Self::Editor => icons::QUERY_LAYOUT_EDITOR,
            Self::Results => icons::QUERY_LAYOUT_RESULTS,
        }
    }
}

struct TextAction {
    button: gtk::Button,
    image: gtk::Image,
}

pub(crate) struct SqlToolbar {
    root: gtk::Overlay,
    allocation: gtk::DrawingArea,
    pickers: gtk::Box,
    actions: gtk::Box,
    execute_split: gtk::Box,
    execute: TextAction,
    stop: TextAction,
    format: TextAction,
    scopes: gtk::MenuButton,
    scope_actions: [(ExecuteScope, gtk::Button); 4],
    notice: gtk::Label,
    pub(crate) recovery: gtk::Button,
    layout: gtk::Button,
    layout_icon: gtk::Image,
    more: gtk::MenuButton,
    more_icon: gtk::Image,
}

impl SqlToolbar {
    pub(crate) fn new(connection: &gtk::Box, catalog: &gtk::Box, editor: &SqlEditor) -> Self {
        let sizing = layout::metrics();
        let groups = gtk::Box::new(gtk::Orientation::Horizontal, sizing.table_top_group_gap);
        groups.set_valign(gtk::Align::Center);
        let pickers = gtk::Box::new(gtk::Orientation::Horizontal, sizing.query_toolbar_item_gap);
        for picker in [connection, catalog] {
            picker.add_css_class("query-top-picker");
            pickers.append(picker);
        }
        groups.append(&pickers);

        let execute = text_action("", "tabs.query_btn_execute", "tabs.query_scope_full");
        execute.button.add_css_class("query-execute-main");
        execute.button.set_focus_on_click(false);
        execute
            .button
            .update_property(&[gtk::accessible::Property::KeyShortcuts("Ctrl+Enter")]);
        let scope_contents = gtk::Box::new(gtk::Orientation::Vertical, layout::gap(Gap::Xxs));
        let scope_menu = gtk::Popover::builder()
            .accessible_role(gtk::AccessibleRole::Menu)
            .child(&scope_contents)
            .build();
        style_menu(&scope_menu);
        let scopes = gtk::MenuButton::builder().popover(&scope_menu).build();
        let scope_actions = ExecuteScope::ENTRIES.map(|(scope, key)| {
            let label = l10n::t(key);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, sizing.table_top_item_gap);
            let title = gtk::Label::new(Some(label));
            title.set_hexpand(true);
            title.set_xalign(0.0);
            content.append(&title);
            let action = gtk::Button::builder()
                .accessible_role(gtk::AccessibleRole::MenuItem)
                .child(&content)
                .build();
            name(&action, label);
            style_menu_entry(&action);
            if let Some((accelerator, accessible_shortcut)) = scope.shortcut() {
                content.append(&gtk::ShortcutLabel::new(accelerator));
                action.update_property(&[gtk::accessible::Property::KeyShortcuts(
                    accessible_shortcut,
                )]);
            }
            scope_contents.append(&action);
            (scope, action)
        });
        let scopes_label = l10n::t("tabs.query_scope_menu");
        name(&scopes, scopes_label);
        scopes.set_tooltip_text(Some(scopes_label));
        scopes.add_css_class("query-control");
        scopes.add_css_class("query-scope-trigger");

        let split = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        split.add_css_class("query-execute-split");
        split.set_valign(gtk::Align::Center);
        split.append(&execute.button);
        split.append(&scopes);
        let stop = text_action(icons::STOP, "tabs.query_stop_label", "tabs.query_stop");
        stop.button
            .update_property(&[gtk::accessible::Property::KeyShortcuts("Escape")]);

        let format = text_action("", "tabs.query_format_label", "tabs.assist_format");
        let (layout, layout_icon) = symbol_button("", l10n::t("tabs.query_layout_menu"));
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, sizing.query_toolbar_item_gap);
        actions.set_valign(gtk::Align::Center);
        actions.append(&split);
        actions.append(&stop.button);
        actions.append(&format.button);
        actions.append(&layout);
        groups.append(&actions);

        let (more, more_contents) = editor.toolbar_options();
        let more_icon = gtk::Image::new();
        more.set_child(Some(&more_icon));
        more.add_css_class("query-control");
        more.add_css_class("query-tool-trigger");
        more.remove_css_class("flat");
        if let Some(popover) = more.popover() {
            style_menu(&popover);
        }
        let menu_gap = layout::gap(Gap::Xxs);
        more_contents.set_spacing(menu_gap);
        let extras = gtk::Box::new(gtk::Orientation::Vertical, menu_gap);
        let undo = menu_button("tabs.query_edit_undo");
        let redo = menu_button("tabs.query_edit_redo");
        let find = menu_button("tabs.query_edit_find");
        let replace = menu_button("tabs.query_edit_replace");
        let go_to = menu_button("tabs.query_edit_go_to_line");
        let comment = menu_button("tabs.query_edit_toggle_comment");
        for item in [&undo, &redo, &find, &replace, &go_to, &comment] {
            extras.append(item);
        }
        editor.connect_toolbar_edit([&undo, &redo, &format.button, &find]);
        editor.connect_toolbar_more(&replace, &go_to, &comment);
        more_contents.append(&extras);

        // Keep the two groups in order at their natural widths. Native scrolling
        // provides access in unusually narrow work areas, and More stays at the right edge.
        let viewport = gtk::Viewport::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        viewport.set_scroll_to_focus(true);
        viewport.set_child(Some(&groups));
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&viewport)
            .build();
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Group)
            .spacing(sizing.table_top_group_gap)
            .margin_start(sizing.table_top_padding)
            .margin_end(sizing.table_top_padding)
            .build();
        name(&row, l10n::t("tabs.query_toolbar"));
        row.add_css_class("sqarvo-query-toolbar");
        let notice = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .max_width_chars(24)
            .visible(false)
            .build();
        notice.add_css_class("caption");
        let recovery = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        recovery.add_css_class("flat");
        row.append(&scroll);
        row.append(&notice);
        row.append(&recovery);
        row.append(more);
        more.set_valign(gtk::Align::Center);

        let allocation = gtk::DrawingArea::new();
        allocation.set_can_target(false);
        let root = gtk::Overlay::new();
        root.set_child(Some(&allocation));
        root.add_overlay(&row);

        let weak = format.button.downgrade();
        editor.widget().connect_visible_notify(move |editor| {
            let Some(format) = weak.upgrade() else { return };
            let visible = editor.is_visible();
            let reason = (!visible).then(|| l10n::t("tabs.query_edit_show_editor"));
            for group in [format.upcast_ref::<gtk::Widget>(), extras.upcast_ref()] {
                group.set_sensitive(visible);
            }
            format.set_tooltip_text(Some(
                reason.unwrap_or_else(|| l10n::t("tabs.assist_format")),
            ));
            describe(&format, reason);
            extras.set_tooltip_text(reason);
        });

        let toolbar = Self {
            root,
            allocation,
            pickers,
            actions,
            execute_split: split,
            execute,
            stop,
            format,
            scopes,
            scope_actions,
            notice,
            recovery,
            layout,
            layout_icon,
            more: more.clone(),
            more_icon,
        };
        toolbar.reapply_metrics(LayoutMode::Split);
        toolbar
    }

    pub(crate) fn add_save_controls(&self, controls: &gtk::Box) {
        self.actions.append(controls);
    }

    pub(crate) fn widget(&self) -> &gtk::Overlay {
        &self.root
    }

    pub(crate) fn connect_execute(&self, execute: impl Fn(ExecuteScope) + 'static) {
        let execute = Rc::new(execute);
        let callback = execute.clone();
        self.execute
            .button
            .connect_clicked(move |_| callback(ExecuteScope::Smart));
        for (scope, action) in &self.scope_actions {
            let execute = execute.clone();
            let scope = *scope;
            let scopes = self.scopes.downgrade();
            action.connect_clicked(move |_| {
                if let Some(scopes) = scopes.upgrade() {
                    scopes.popdown();
                }
                execute(scope);
            });
        }
    }

    pub(crate) fn connect_cancel(&self, stop: impl Fn() + 'static) {
        self.stop.button.connect_clicked(move |_| stop());
    }

    pub(crate) fn layout_button(&self) -> &gtk::Button {
        &self.layout
    }

    pub(crate) fn show_notice(&self, message: Option<&str>) {
        self.notice.set_text(message.unwrap_or_default());
        self.notice.set_tooltip_text(message);
        describe(&self.notice, message);
        self.notice.set_visible(message.is_some());
    }

    pub(crate) fn show_recovery(&self, reason: Option<&str>) {
        self.set_recovery_label("shell.recovery_btn_restart");
        self.recovery.set_tooltip_text(reason);
        describe(&self.recovery, reason);
        self.recovery.set_visible(reason.is_some());
        self.show_notice(reason);
    }

    pub(crate) fn set_recovery_label(&self, key: &'static str) {
        self.recovery.set_label(l10n::t(key));
    }

    pub(crate) fn sync_layout(
        &self,
        current: LayoutMode,
        results_available: bool,
        status: Option<&str>,
    ) {
        icons::apply_query_layout_icon(&self.layout_icon, current.icons());
        let next = l10n::t(current.next(results_available).command_key());
        self.layout.set_tooltip_text(Some(next));
        let details = status.map(|status| {
            format!(
                "{next}
{status}"
            )
        });
        describe(&self.layout, Some(details.as_deref().unwrap_or(next)));
    }

    pub(crate) fn sync_execute(
        &self,
        has_selection: bool,
        selection_available: bool,
        executable: bool,
        execute_reason: Option<&str>,
        cancellable: bool,
        cancel_reason: Option<&str>,
    ) {
        let (label, tip) = if has_selection {
            (
                "tabs.query_scope_selection",
                "tabs.query_btn_execute_selected_tip",
            )
        } else {
            ("tabs.query_scope_full", "tabs.query_btn_execute_tip")
        };
        name(&self.execute.button, l10n::t(label));
        let tip = l10n::t(tip);
        if let Some(reason) = execute_reason {
            self.execute
                .button
                .set_tooltip_text(Some(&format!("{tip}\n{reason}")));
        } else {
            self.execute.button.set_tooltip_text(Some(tip));
        }
        describe(&self.execute.button, execute_reason);
        self.execute.button.set_sensitive(executable);
        self.scopes.set_tooltip_text(Some(
            execute_reason.unwrap_or_else(|| l10n::t("tabs.query_scope_menu")),
        ));
        describe(&self.scopes, execute_reason);
        self.scopes.set_sensitive(executable);
        for (scope, action) in &self.scope_actions {
            let reason = if matches!(scope, ExecuteScope::Selection) && !selection_available {
                Some(l10n::t("tabs.query_scope_selection_needed"))
            } else {
                None
            };
            action.set_sensitive(executable && reason.is_none());
            action.set_tooltip_text(reason);
            describe(action, reason);
        }
        self.stop.button.set_sensitive(cancellable);
        let stop_tip = cancel_reason.unwrap_or_else(|| {
            l10n::t(if cancellable {
                "tabs.query_stop"
            } else {
                "tabs.query_stop_idle"
            })
        });
        self.stop.button.set_tooltip_text(Some(stop_tip));
        describe(&self.stop.button, (!cancellable).then_some(stop_tip));
    }

    pub(crate) fn owns_transient_input(&self) -> bool {
        [&self.scopes, &self.more]
            .into_iter()
            .any(|menu| menu.popover().is_some_and(|popup| popup.is_mapped()))
    }

    pub(crate) fn reapply_metrics(&self, current: LayoutMode) {
        let m = layout::metrics();
        let tier = layout::current_tier();
        let (execute, more) = icons::query_toolbar_icons(tier);
        self.execute.image.set_icon_name(Some(execute));
        self.format
            .image
            .set_icon_name(Some(icons::query_format_icon(tier)));
        self.more_icon.set_icon_name(Some(more));
        self.more_icon.set_pixel_size(m.icon_box);
        icons::apply_query_layout_icon(&self.layout_icon, current.icons());

        self.allocation.set_content_height(m.table_top_height);
        // Box spacing and margins use values on the shared Gap ladder. The
        // window's density pass remaps them after this call.
        for action in [&self.execute, &self.stop, &self.format] {
            action.image.set_pixel_size(m.icon_box);
            action.button.set_size_request(-1, m.table_top_button);
        }
        self.layout
            .set_size_request(m.table_top_button, m.table_top_button);
        self.more
            .set_size_request(m.table_top_button, m.table_top_button);
        self.scopes
            .set_size_request(m.query_toolbar_scope_width, m.table_top_button);
    }

    pub(crate) fn qa_dimensions(&self) -> String {
        let buttons = [
            ("execute", self.execute.button.upcast_ref::<gtk::Widget>()),
            ("scope", self.scopes.upcast_ref()),
            ("stop", self.stop.button.upcast_ref()),
            ("format", self.format.button.upcast_ref()),
            ("layout", self.layout.upcast_ref()),
            ("more", self.more.upcast_ref()),
        ];
        let sizes = buttons
            .into_iter()
            .map(|(name, button)| {
                format!(
                    "top_{name}_w={} top_{name}_h={}",
                    button.width(),
                    button.height()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let gap = |left: &gtk::Widget, right: &gtk::Widget| {
            left.compute_bounds(&self.root)
                .zip(right.compute_bounds(&self.root))
                .map_or(0, |(left, right)| {
                    let (start, end) = if left.x() <= right.x() {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    (end.x() - start.x() - start.width()).round() as i32
                })
        };
        format!(
            "top_h={} top_binding_h={} top_execution_h={} top_editing_h={} top_icon_px={} top_binding_actions_gap={} top_execute_stop_gap={} top_stop_format_gap={} top_format_layout_gap={} {sizes}",
            self.allocation.height(),
            self.pickers.height(),
            self.actions.height(),
            self.actions.height(),
            self.execute.image.pixel_size(),
            gap(self.pickers.upcast_ref(), self.actions.upcast_ref()),
            gap(
                self.execute_split.upcast_ref(),
                self.stop.button.upcast_ref()
            ),
            gap(
                self.stop.button.upcast_ref(),
                self.format.button.upcast_ref()
            ),
            gap(self.format.button.upcast_ref(), self.layout.upcast_ref()),
        )
    }
}

fn name(widget: &impl IsA<gtk::Accessible>, name: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
}

fn describe(widget: &impl IsA<gtk::Accessible>, reason: Option<&str>) {
    if let Some(reason) = reason {
        widget.update_property(&[gtk::accessible::Property::Description(reason)]);
    } else {
        widget.reset_property(gtk::AccessibleProperty::Description);
    }
}

fn symbol_button(icon: &str, label: &str) -> (gtk::Button, gtk::Image) {
    let image = if icon.is_empty() {
        gtk::Image::new()
    } else {
        gtk::Image::from_icon_name(icon)
    };
    let button = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .child(&image)
        .build();
    button.add_css_class("query-control");
    button.add_css_class("query-icon-button");
    button.set_tooltip_text(Some(label));
    name(&button, label);
    (button, image)
}

fn text_action(icon: &str, label: &'static str, accessible_name: &'static str) -> TextAction {
    let image = gtk::Image::from_icon_name(icon);
    let label = gtk::Label::new(Some(l10n::t(label)));
    let content = gtk::Box::new(
        gtk::Orientation::Horizontal,
        layout::metrics().query_toolbar_icon_text_gap,
    );
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Center);
    content.append(&image);
    content.append(&label);
    let button = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .child(&content)
        .build();
    let accessible_name = l10n::t(accessible_name);
    name(&button, accessible_name);
    button.set_tooltip_text(Some(accessible_name));
    button.add_css_class("query-control");
    button.add_css_class("query-text-button");
    TextAction { button, image }
}

fn menu_button(key: &'static str) -> gtk::Button {
    let title = l10n::t(key);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    let button = gtk::Button::builder().child(&label).build();
    name(&button, title);
    style_menu_entry(&button);
    button
}

fn style_menu(popover: &gtk::Popover) {
    for class in ["table-tool-panel", "table-tool-more", "query-tool-menu"] {
        popover.add_css_class(class);
    }
}

fn style_menu_entry(button: &gtk::Button) {
    button.add_css_class("flat");
    button.add_css_class("table-tool-button");
    button.add_css_class("table-tool-entry");
}
