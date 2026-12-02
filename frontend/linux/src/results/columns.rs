//! Native column visibility panel for the current result.

use std::rc::Rc;

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;

use super::ResultsView;
use crate::l10n;
use crate::layout::{Gap, gap, metrics};

pub(super) fn column_picker() -> gtk::Popover {
    let popover = gtk::Popover::builder().autohide(true).build();
    popover.add_css_class("table-tool-panel");
    popover.update_property(&[gtk::accessible::Property::Label(l10n::t(
        "data_page.cc_label",
    ))]);
    popover
}

impl ResultsView {
    pub(super) fn connect_column_picker(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            let mut hovered = view.grid.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(widget) = hovered {
                if widget.css_name() == "header" {
                    let point = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
                    view.show_column_picker(Some(&point));
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    break;
                }
                hovered = widget.parent();
            }
        });
        self.grid.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let mods = modifiers & gtk::accelerator_get_default_mod_mask();
            if ((key == gdk::Key::F10 && mods == gdk::ModifierType::SHIFT_MASK)
                || (key == gdk::Key::Menu && mods.is_empty()))
                && let Some(view) = weak.upgrade()
                && !view.has_grid_command_target()
            {
                view.show_column_picker(None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.grid.add_controller(keys);
    }

    fn show_column_picker(self: &Rc<Self>, point: Option<&gdk::Rectangle>) {
        let count = self.column_views.borrow().len();
        if count == 0 || self.owns_local_editor() {
            return;
        }
        let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        let search = gtk::SearchEntry::builder()
            .placeholder_text(l10n::t("data_page.cc_search"))
            .build();
        root.append(&search);
        let options = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        let visible_count = gtk::Label::new(None);
        let bulk = gtk::Button::new();
        footer.append(&visible_count);
        footer.append(&bulk);
        let revision = self.result_revision();
        let syncing = Rc::new(std::cell::Cell::new(false));
        let update_footer = {
            let weak = Rc::downgrade(self);
            let count_label = visible_count.clone();
            let bulk = bulk.clone();
            let render = move || {
                let Some(view) = weak.upgrade() else { return };
                let visible = view
                    .columns
                    .borrow()
                    .iter()
                    .skip(1)
                    .take(count)
                    .filter(|column| column.is_visible())
                    .count();
                count_label.set_text(&l10n::tf(
                    "data_page.cc_count",
                    &[("shown", visible.to_string()), ("total", count.to_string())],
                ));
                bulk.set_label(l10n::t(if visible == count {
                    "data_page.cc_show_none"
                } else {
                    "data_page.cc_show_all"
                }));
            };
            Rc::new(render)
        };
        let mut checks = Vec::with_capacity(count);
        for (index, column) in self.columns.borrow().iter().skip(1).take(count).enumerate() {
            let title = column.title().unwrap_or_default();
            let check = gtk::CheckButton::with_label(&title);
            check.set_active(column.is_visible());
            let weak = Rc::downgrade(self);
            let sync = Rc::clone(&syncing);
            let update_footer = Rc::clone(&update_footer);
            check.connect_toggled(move |check| {
                if sync.get() {
                    return;
                }
                let Some(view) = weak
                    .upgrade()
                    .filter(|view| view.result_revision() == revision && !view.owns_local_editor())
                else {
                    return;
                };
                view.settle_scroll_layout();
                view.set_column_visible(index, check.is_active());
                view.publish_visible_fields();
                update_footer();
            });
            options.append(&check);
            checks.push((title.to_lowercase(), check));
        }
        search.connect_search_changed({
            let checks = checks.clone();
            move |search| {
                let text = search.text().to_lowercase();
                for (title, check) in &checks {
                    check.set_visible(title.contains(&text));
                }
            }
        });
        let first = checks.first().map(|(_, check)| check.clone());
        bulk.connect_clicked({
            let weak = Rc::downgrade(self);
            let update_footer = Rc::clone(&update_footer);
            move |_| {
                let Some(view) = weak
                    .upgrade()
                    .filter(|view| view.result_revision() == revision && !view.owns_local_editor())
                else {
                    return;
                };
                view.settle_scroll_layout();
                let show = checks.iter().any(|(_, check)| !check.is_active());
                syncing.set(true);
                for (index, (_, check)) in checks.iter().enumerate() {
                    view.set_column_visible(index, show);
                    check.set_active(show);
                }
                syncing.set(false);
                view.publish_visible_fields();
                update_footer();
            }
        });
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(metrics().query_menu_max_height)
            .propagate_natural_height(true)
            .child(&options)
            .build();
        root.append(&scroller);
        root.append(&footer);
        update_footer();
        self.column_picker.set_child(Some(&root));
        self.column_picker.set_pointing_to(point);
        self.column_picker.popup();
        if let Some(first) = first {
            first.grab_focus();
        }
    }

    fn set_column_visible(&self, index: usize, visible: bool) {
        if let Some(column) = self.columns.borrow().get(index + 1).cloned() {
            self.row_store()
                .imp()
                .visibility
                .borrow_mut()
                .set_visible(index, visible);
            column.set_visible(visible);
        }
    }
}
