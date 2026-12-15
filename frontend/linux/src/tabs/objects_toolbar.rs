//! Native controls for the fixed Objects page. The page owns action targets.

use gtk::prelude::*;

use crate::icons;
use crate::l10n;
use crate::layout::{self, Metrics, Tier};
use crate::object_commands::Command;

pub(super) struct ObjectsToolbar {
    pub(super) root: gtk::Box,
    pub(super) create: gtk::Button,
    pub(super) refresh: gtk::Button,
    pub(super) more: gtk::MenuButton,
    new_icon: gtk::Image,
    new_caption: gtk::Label,
    new_content: gtk::Box,
    refresh_icon: gtk::Image,
    refresh_content: gtk::Box,
    more_icon: gtk::Image,
}

impl ObjectsToolbar {
    pub(super) fn new(columns: &gtk::MenuButton, search_slot: &gtk::Box) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Toolbar)
            .build();
        root.add_css_class("objects-toolbar");
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "objects_page.toolbar",
        ))]);

        let new_label = Command::NewTable.label();
        let new_icon = gtk::Image::new();
        let new_content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        new_content.append(&new_icon);
        let new_caption = gtk::Label::new(Some(new_label));
        new_content.append(&new_caption);
        let create = gtk::Button::builder().child(&new_content).build();
        create.update_property(&[gtk::accessible::Property::Label(new_label)]);

        create.set_valign(gtk::Align::Center);
        create.add_css_class("query-control");
        create.set_visible(false);

        let refresh_name = Command::Refresh.label();
        let refresh_icon = gtk::Image::from_icon_name(icons::REFRESH_PAGE);
        let refresh_content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        refresh_content.append(&refresh_icon);
        refresh_content.append(&gtk::Label::new(Some(refresh_name)));
        let refresh = gtk::Button::builder()
            .child(&refresh_content)
            .valign(gtk::Align::Center)
            .build();
        refresh.add_css_class("query-control");
        refresh.update_property(&[gtk::accessible::Property::Label(refresh_name)]);

        let more_name = l10n::t("objects_page.toolbar_more");
        let more_icon = gtk::Image::new();
        let more = gtk::MenuButton::builder()
            .child(&more_icon)
            .valign(gtk::Align::Center)
            .build();
        more.add_css_class("query-control");
        more.add_css_class("objects-action-icon");
        more.update_property(&[gtk::accessible::Property::Label(more_name)]);

        // A flexible, zero-minimum slot absorbs extra width without feeding
        // the last allocated search width back into window measurement.
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        root.append(&create);
        root.append(&refresh);
        root.append(&more);
        root.append(&spacer);
        root.append(columns);
        root.append(search_slot);

        let toolbar = Self {
            root,
            create,
            new_icon,
            new_caption,
            new_content,
            refresh,
            more,
            refresh_icon,
            refresh_content,
            more_icon,
        };
        toolbar.apply_metrics(layout::current_tier(), &layout::metrics());
        toolbar
    }

    pub(super) fn apply_metrics(&self, tier: Tier, metrics: &Metrics) {
        icons::apply_query_layout_icon(&self.new_icon, icons::OBJECT_CREATE);
        self.new_content
            .set_spacing(metrics.query_toolbar_icon_text_gap);
        self.root.set_height_request(metrics.table_top_height);
        self.root.set_spacing(metrics.query_toolbar_item_gap);
        self.refresh_content
            .set_spacing(metrics.query_toolbar_icon_text_gap);
        self.refresh_icon.set_pixel_size(metrics.icon_box);
        let (_, more) = icons::query_toolbar_icons(tier);
        self.more_icon.set_icon_name(Some(more));
        self.more_icon.set_pixel_size(metrics.icon_box);
    }

    pub(super) fn set_create_label(&self, label: Option<&str>) {
        if let Some(title) = label {
            self.new_caption.set_text(title);
            self.create
                .update_property(&[gtk::accessible::Property::Label(title)]);
        }
        self.create.set_visible(label.is_some());
    }

    pub(super) fn set_availability(&self, has_scope: bool, loading: bool, has_commands: bool) {
        let no_scope = l10n::t("objects_page.toolbar_no_scope");
        self.create.set_sensitive(has_scope && !loading);
        self.create
            .set_tooltip_text(loading.then(|| l10n::t("objects_page.status_loading")));
        self.refresh.set_sensitive(has_scope && !loading);
        self.refresh.set_tooltip_text(Some(if !has_scope {
            no_scope
        } else if loading {
            l10n::t("objects_page.status_loading")
        } else {
            Command::Refresh.label()
        }));
        self.more.set_sensitive(has_scope && has_commands);
        self.more.set_tooltip_text(Some(if !has_scope {
            no_scope
        } else if !has_commands {
            l10n::t("objects_page.toolbar_no_selection")
        } else {
            l10n::t("objects_page.toolbar_more")
        }));
    }
}
