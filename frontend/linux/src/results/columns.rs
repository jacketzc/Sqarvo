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
            {
                view.show_column_picker(None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.grid.add_controller(keys);
    }

    fn show_column_picker(self: &Rc<Self>, point: Option<&gdk::Rectangle>) {
        let columns = self.columns.borrow();
        let count = self.column_views.borrow().len();
        if count == 0 {
            return;
        }
        let options = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let revision = self.result_revision();
        for (index, column) in columns.iter().skip(1).take(count).enumerate() {
            let title = column.title().unwrap_or_default();
            let check = gtk::CheckButton::with_label(&title);
            check.set_active(column.is_visible());
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                let Some(view) = weak
                    .upgrade()
                    .filter(|view| view.result_revision() == revision)
                else {
                    return;
                };
                let visible = check.is_active();
                let column = view.columns.borrow().get(index + 1).cloned();
                if let Some(column) = column {
                    view.settle_scroll_layout();
                    view.store
                        .borrow()
                        .imp()
                        .visibility
                        .borrow_mut()
                        .set_visible(index, visible);
                    column.set_visible(visible);
                }
            });
            options.append(&check);
        }
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(metrics().query_menu_max_height)
            .propagate_natural_height(true)
            .child(&options)
            .build();
        self.column_picker.set_child(Some(&scroller));
        self.column_picker.set_pointing_to(point);
        self.column_picker.popup();
    }
}
