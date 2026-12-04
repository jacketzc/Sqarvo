//! Native design-pane splitters and local action bars.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::{glib, prelude::*};

use crate::{
    icons, l10n,
    layout::{self, Metrics, Tier},
    sql_page::split::WorkspaceSplit,
};

static NEXT_SPLIT_PROBE_ID: AtomicU64 = AtomicU64::new(1);

/// Shared short name field and trailing namespace for structure designers.
pub(crate) fn name_row(name_label: &str, name: &str, scope: &str) -> (gtk::Box, gtk::Entry) {
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    heading.add_css_class("design-name-row");
    heading.append(&gtk::Label::new(Some(name_label)));
    let fields = gtk::Grid::builder()
        .column_homogeneous(true)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    let entry = gtk::Entry::builder()
        .text(name)
        .width_chars(1)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    entry.add_css_class("design-table-name");
    entry.connect_editable_notify(|entry| {
        if entry.is_editable() {
            entry.remove_css_class("read-only");
        } else {
            entry.add_css_class("read-only");
        }
    });
    entry.update_property(&[gtk::accessible::Property::Label(name_label)]);
    fields.attach(&entry, 0, 0, 1, 1);
    let target = gtk::Label::new(Some(scope));
    target.set_ellipsize(gtk::pango::EllipsizeMode::End);
    target.set_width_chars(1);
    target.set_hexpand(true);
    target.set_xalign(1.0);
    target.set_tooltip_text(Some(scope));
    target.add_css_class("dim-label");
    fields.attach(&target, 1, 0, 3, 1);
    heading.append(&fields);
    (heading, entry)
}

pub(super) struct DesignSplit {
    paned: gtk::Paned,
    controller: Rc<WorkspaceSplit>,
}

impl DesignSplit {
    pub(super) fn new(
        start: &impl IsA<gtk::Widget>,
        end: &impl IsA<gtk::Widget>,
        label: &'static str,
    ) -> Self {
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .start_child(start)
            .end_child(end)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(true)
            .shrink_end_child(true)
            .wide_handle(true)
            .vexpand(true)
            .build();
        paned.add_css_class("design-split");
        paned.update_property(&[
            gtk::accessible::Property::Label(label),
            gtk::accessible::Property::Description(l10n::t("table_design.split_help")),
        ]);
        let controller = WorkspaceSplit::for_design(paned.clone());
        if std::env::var_os("SQARVO_QA_DESIGN_SPLIT").is_some() {
            let instance = NEXT_SPLIT_PROBE_ID.fetch_add(1, Ordering::Relaxed);
            let controller = Rc::downgrade(&controller);
            let last = Rc::new(RefCell::new(String::new()));
            paned.connect_map({
                let last = last.clone();
                move |_| last.borrow_mut().clear()
            });
            paned.add_tick_callback(move |paned, _| {
                let Some(controller) = controller.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !paned.is_mapped() {
                    return glib::ControlFlow::Continue;
                }
                let line = format!(
                    "section={label} instance={instance} focused={} {}",
                    paned.has_focus(),
                    controller.qa_probe()
                );
                if *last.borrow() != line {
                    eprintln!("[qa.design-split] {line}");
                    last.replace(line);
                }
                glib::ControlFlow::Continue
            });
        }
        Self { paned, controller }
    }

    pub(super) fn widget(&self) -> &gtk::Paned {
        &self.paned
    }

    pub(super) fn apply_metrics(&self, _metrics: &Metrics) {
        self.controller.layout_changed();
    }
}

pub(super) struct ActionBar {
    scroll: gtk::ScrolledWindow,
    actions: gtk::Box,
}

impl ActionBar {
    pub(super) fn new(label: &str) -> Self {
        let actions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Toolbar)
            .build();
        actions.add_css_class("design-action-bar");
        actions.update_property(&[gtk::accessible::Property::Label(label)]);
        // Allow narrow layouts to scroll within the action strip while the rest
        // of the workspace retains its normal width and focus order.
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .overlay_scrolling(true)
            .child(&actions)
            .build();
        Self { scroll, actions }
    }

    pub(super) fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroll
    }

    pub(super) fn append(&self, child: &impl IsA<gtk::Widget>) {
        self.actions.append(child);
    }

    pub(super) fn apply_metrics(&self, metrics: &Metrics) {
        self.actions.set_spacing(metrics.query_toolbar_item_gap);
        self.actions.set_height_request(metrics.table_top_height);
        self.scroll.set_min_content_height(metrics.table_top_height);
    }
}

pub(crate) struct ActionButton {
    widget: gtk::Button,
    content: gtk::Box,
    icon: gtk::Image,
    icon_name: &'static str,
    label: &'static str,
}

impl ActionButton {
    pub(crate) fn new(icon_name: &'static str, label: &'static str) -> Self {
        Self::with_caption(icon_name, label, label)
    }

    pub(super) fn with_caption(
        icon_name: &'static str,
        label: &'static str,
        caption: &str,
    ) -> Self {
        let icon = gtk::Image::from_icon_name(action_icon(icon_name));
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.append(&icon);
        content.append(&gtk::Label::new(Some(caption)));
        let widget = gtk::Button::builder()
            .child(&content)
            .valign(gtk::Align::Center)
            .build();
        widget.add_css_class("design-action");
        widget.update_property(&[gtk::accessible::Property::Label(label)]);
        Self {
            widget,
            content,
            icon,
            icon_name,
            label,
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Button {
        &self.widget
    }

    pub(crate) fn set_reason(&self, reason: Option<&str>) {
        self.widget.set_sensitive(reason.is_none());
        self.widget
            .set_tooltip_text(Some(reason.unwrap_or(self.label)));
        if let Some(reason) = reason {
            self.widget
                .update_property(&[gtk::accessible::Property::Description(reason)]);
        } else {
            self.widget
                .reset_property(gtk::AccessibleProperty::Description);
        }
    }

    pub(crate) fn apply_metrics(&self, metrics: &Metrics) {
        self.content
            .set_spacing(metrics.query_toolbar_icon_text_gap);
        self.icon.set_icon_name(Some(action_icon(self.icon_name)));
        self.icon.set_pixel_size(metrics.icon_box);
        self.widget.set_height_request(metrics.table_top_button);
    }

    pub(crate) fn set_icon(&self, icon: &'static str) {
        self.icon.set_icon_name(Some(icon));
    }
}

/// The design toolbar uses the approved object-shape resources. The same
/// actions on the data and SQL surfaces retain their own registered icons.
fn action_icon(name: &'static str) -> &'static str {
    let tier = layout::current_tier();
    let variant = match tier {
        Tier::Compact => 0,
        Tier::Comfortable => 1,
        Tier::Large => 2,
    };
    match name {
        icons::ADD_ROW => icons::OBJECT_CREATE[variant],
        icons::DELETE_ROWS => icons::OBJECT_DELETE[variant],
        "document-edit-symbolic" => icons::object_design(tier),
        _ => name,
    }
}
