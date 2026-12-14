//! Native view toolbar and bounded read-only result presentation.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;

use crate::backend::schema::ViewData;
use crate::icons;
use crate::l10n;
use crate::layout::{Metrics, Tier};
use crate::proto::services::v1::ViewPreviewState;
use crate::results::{ResultsView, RunState};
use crate::table_design::chrome::ActionButton;

pub(super) struct Toolbar {
    scroll: gtk::ScrolledWindow,
    row: gtk::Box,
    pub run: ActionButton,
    pub stop: ActionButton,
    pub format: ActionButton,
    pub save: ActionButton,
    pub restore: gtk::Button,
    pub retry: gtk::Button,
    status: gtk::Label,
    format_item: gtk::Button,
    menu: gtk::Popover,
    more: gtk::MenuButton,
    more_icon: gtk::Image,
    narrow: Cell<bool>,
    requested: Cell<i32>,
}

impl Toolbar {
    pub(super) fn new() -> Rc<Self> {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Toolbar)
            .build();
        row.add_css_class("view-design-actions");
        row.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "view_design.toolbar",
        ))]);
        let run = ActionButton::new(
            icons::query_toolbar_icons(Tier::Compact).0,
            l10n::t("view_design.run"),
        );
        let stop = ActionButton::new(icons::STOP, l10n::t("view_design.stop"));
        run.widget().set_visible(false);
        stop.widget().set_visible(false);
        let format = ActionButton::new(
            icons::query_format_icon(Tier::Compact),
            l10n::t("view_design.format"),
        );
        let save = ActionButton::new(SAVE_ICONS[0], l10n::t("view_design.save"));
        for action in [&run, &stop, &format] {
            row.append(action.widget());
        }
        let status = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .width_chars(1)
            .max_width_chars(1)
            .build();
        status.add_css_class("design-status");
        status.add_css_class("dim-label");
        let retry = gtk::Button::builder()
            .label(l10n::t("table_design.retry"))
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        retry.add_css_class("design-action");
        row.append(&status);
        row.append(&retry);

        let options = gtk::Box::new(gtk::Orientation::Vertical, 0);
        options.add_css_class("query-tools-menu");
        let item = |key| {
            let button = gtk::Button::with_label(l10n::t(key));
            button.add_css_class("flat");
            options.append(&button);
            button
        };
        let format_item = item("view_design.format");
        let restore = item("view_design.preview_restore");
        let menu = gtk::Popover::builder()
            .has_arrow(false)
            .child(&options)
            .build();
        let more_icon = gtk::Image::new();
        let more = gtk::MenuButton::builder()
            .child(&more_icon)
            .popover(&menu)
            .valign(gtk::Align::Center)
            .build();
        more.add_css_class("view-design-more");
        more.add_css_class("query-control");
        more.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "view_design.more",
        ))]);
        more.set_tooltip_text(Some(l10n::t("view_design.more")));
        row.append(&more);
        row.append(save.widget());
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .overlay_scrolling(true)
            .child(&row)
            .build();
        let toolbar = Rc::new(Self {
            scroll,
            row,
            run,
            stop,
            format,
            save,
            restore,
            retry,
            status,
            format_item,
            menu,
            more,
            more_icon,
            narrow: Cell::new(false),
            requested: Cell::new(0),
        });
        let menu = toolbar.menu.downgrade();
        let button = toolbar.format.widget().downgrade();
        toolbar.format_item.connect_clicked(move |_| {
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
            if let Some(button) = button
                .upgrade()
                .filter(gtk::prelude::WidgetExt::is_sensitive)
            {
                button.emit_clicked();
            }
        });
        let weak = Rc::downgrade(&toolbar);
        toolbar.scroll.add_tick_callback(move |scroll, _| {
            let Some(toolbar) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            toolbar.fit(scroll.width());
            gtk::glib::ControlFlow::Continue
        });
        toolbar
    }

    pub(super) fn set_status(&self, message: &str) {
        self.status.set_text(message);
        self.status
            .set_tooltip_text((!message.is_empty()).then_some(message));
        self.status
            .update_property(&[gtk::accessible::Property::Description(message)]);
    }

    pub(super) fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroll
    }

    pub(super) fn set_actions(&self, editable: bool, saved_actions: bool, restore: bool) {
        self.format.widget().set_sensitive(editable);
        self.format_item.set_sensitive(editable);
        self.save.widget().set_visible(saved_actions);
        if self.format_item.get_visible() != saved_actions {
            self.requested.set(0);
        }
        self.format_item.set_visible(saved_actions);
        self.restore.set_visible(restore);
        self.fit(self.scroll.width());
    }

    pub(super) fn restored(&self) {
        self.menu.popdown();
    }

    fn fit(&self, width: i32) {
        let edit_actions = self.format_item.get_visible();
        if self.requested.get() == 0 {
            self.format.widget().set_visible(edit_actions);
            self.more.set_visible(false);
            let (_, required, _, _) = self.row.measure(gtk::Orientation::Horizontal, -1);
            self.requested.set(required);
        }
        let narrow = edit_actions && width > 0 && width < self.requested.get();
        if self.narrow.replace(narrow) != narrow {
            self.menu.popdown();
        }
        self.format.widget().set_visible(edit_actions && !narrow);
        self.format_item.set_child_visible(narrow);
        self.more.set_visible(narrow || self.restore.get_visible());
    }

    pub(super) fn apply_metrics(&self, tier: Tier, metrics: &Metrics) {
        self.row.set_spacing(metrics.query_toolbar_item_gap);
        self.row.set_height_request(metrics.table_top_height);
        self.scroll.set_min_content_height(metrics.table_top_height);
        self.retry.set_height_request(metrics.table_top_button);
        for button in [&self.run, &self.stop, &self.format, &self.save] {
            button.apply_metrics(metrics);
        }
        let (execute, more) = icons::query_toolbar_icons(tier);
        let index = match tier {
            Tier::Compact => 0,
            Tier::Comfortable => 1,
            Tier::Large => 2,
        };
        self.run.set_icon(execute);
        self.format.set_icon(icons::query_format_icon(tier));
        self.save.set_icon(SAVE_ICONS[index]);
        self.more.set_height_request(metrics.table_top_button);
        self.more_icon.set_icon_name(Some(more));
        self.more_icon.set_pixel_size(metrics.icon_box);
        self.requested.set(0);
        self.fit(self.scroll.width());
    }
}

const SAVE_ICONS: [&str; 3] = [
    "sqarvo-phase3-designer-save-16-symbolic",
    "sqarvo-phase3-designer-save-20-symbolic",
    "sqarvo-phase3-designer-save-24-symbolic",
];
const PREVIEW_ROW_LIMIT: u64 = 100;

pub(super) struct PreviewPane {
    pub root: gtk::Box,
    pub close: gtk::Button,
    toolbar: gtk::Box,
    status: gtk::Label,
    results: Rc<ResultsView>,
    visible_result: Cell<bool>,
    stale: Cell<bool>,
    in_flight: Cell<bool>,
    summary: RefCell<String>,
}

impl PreviewPane {
    pub(super) fn new() -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .vexpand(true)
            .visible(false)
            .build();
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "view_design.preview_result",
        ))]);
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        toolbar.add_css_class("view-preview-toolbar");
        let status = gtk::Label::new(None);
        status.set_hexpand(true);
        status.set_width_chars(1);
        status.set_xalign(0.0);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.add_css_class("design-status");
        let title = gtk::Label::new(Some(l10n::t("view_design.preview_result")));
        let limit = gtk::Label::new(Some(&l10n::tf(
            "view_design.preview_limit",
            &[("rows", PREVIEW_ROW_LIMIT.to_string())],
        )));
        limit.add_css_class("design-status");
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.set_valign(gtk::Align::Center);
        close.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "view_design.preview_close",
        ))]);
        close.set_tooltip_text(Some(l10n::t("view_design.preview_close")));
        toolbar.append(&title);
        toolbar.append(&status);
        toolbar.append(&limit);
        toolbar.append(&close);
        let (results, grid) = ResultsView::for_view_preview();
        root.append(&toolbar);
        root.append(&grid);
        Self {
            root,
            close,
            toolbar,
            status,
            results,
            visible_result: Cell::new(false),
            stale: Cell::new(false),
            in_flight: Cell::new(false),
            summary: RefCell::new(String::new()),
        }
    }

    pub(super) fn begin(&self) {
        self.visible_result.set(true);
        self.stale.set(false);
        self.in_flight.set(true);
        self.results.reset();
        self.results.set_state(RunState::Loading, 0, false, None);
        self.set_summary(l10n::t("view_design.preview_running"));
        self.set_shown(true);
    }

    pub(super) fn stopping(&self) {
        self.set_summary(l10n::t("view_design.preview_stopping"));
    }

    pub(super) fn stop_unconfirmed(&self) {
        self.set_summary(l10n::t("view_design.preview_stop_unconfirmed"));
    }

    pub(super) fn complete(&self, mut data: ViewData) {
        let rows = data.rows.len().try_into().unwrap_or(u64::MAX);
        if !data.columns.is_empty() {
            self.results.set_columns(&data.columns);
        }
        self.results
            .append_rows_only(std::mem::take(&mut data.rows), rows);
        let (state, text, note) = match data.state {
            ViewPreviewState::Complete if rows == 0 => (
                RunState::Empty,
                l10n::tf(
                    "view_design.preview_returned",
                    &[("rows", rows.to_string())],
                ),
                None,
            ),
            ViewPreviewState::Complete => (
                RunState::Complete,
                l10n::tf(
                    if rows == PREVIEW_ROW_LIMIT {
                        "view_design.preview_shown"
                    } else {
                        "view_design.preview_returned"
                    },
                    &[("rows", rows.to_string())],
                ),
                None,
            ),
            ViewPreviewState::RowLimit => (
                RunState::Limited,
                l10n::tf("view_design.preview_capped", &[("rows", rows.to_string())]),
                None,
            ),
            ViewPreviewState::ByteLimit => (
                RunState::Limited,
                l10n::tf(
                    "view_design.preview_payload_capped",
                    &[("rows", rows.to_string())],
                ),
                Some(l10n::t("view_design.preview_budget")),
            ),
            ViewPreviewState::Cancelled => (
                RunState::Cancelled,
                l10n::t("view_design.preview_cancelled").to_owned(),
                None,
            ),
            ViewPreviewState::TimedOut => (
                RunState::Error,
                l10n::t("view_design.preview_timed_out").to_owned(),
                Some(l10n::t("view_design.preview_timed_out")),
            ),
            _ => {
                self.failed(l10n::t("view_design.preview_unverified"));
                return;
            }
        };
        self.in_flight.set(false);
        self.results.set_state(state, rows, false, note);
        self.set_summary(&text);
    }

    pub(super) fn failed(&self, message: &str) {
        self.in_flight.set(false);
        self.results
            .set_state(RunState::Error, 0, false, Some(message));
        self.set_summary(l10n::t("view_design.preview_failed"));
        self.status.set_tooltip_text(Some(message));
    }

    pub(super) fn cancel_pending(&self) {
        self.in_flight.set(false);
        self.results.set_state(RunState::Cancelled, 0, false, None);
        self.set_summary(l10n::t("view_design.preview_cancelled"));
    }

    pub(super) fn mark_stale(&self) {
        if self.visible_result.get() && !self.stale.replace(true) {
            self.render();
        }
    }

    pub(super) fn set_shown(&self, shown: bool) {
        self.root.set_visible(shown);
        self.results.set_workspace_visible(shown);
    }

    pub(super) fn restorable(&self) -> bool {
        self.visible_result.get() && !self.root.get_visible()
    }

    fn set_summary(&self, text: &str) {
        self.summary.replace(text.to_owned());
        self.render();
    }

    fn render(&self) {
        let summary = self.summary.borrow();
        self.status
            .set_text(if self.stale.get() && !self.in_flight.get() {
                l10n::t("view_design.preview_stale")
            } else {
                &summary
            });
        self.status.set_tooltip_text(Some(&summary));
        self.close.set_sensitive(!self.in_flight.get());
    }

    pub(super) fn apply_metrics(&self, metrics: &Metrics) {
        self.toolbar
            .set_height_request(metrics.query_result_toolbar_height);
        self.toolbar.set_spacing(metrics.query_result_toolbar_gap);
        self.close
            .set_height_request(metrics.query_result_toolbar_button_height);
        self.close
            .set_width_request(metrics.query_result_toolbar_button_height);
    }
}
