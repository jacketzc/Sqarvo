//! Read-only SQL execution log and its focus-scoped native find controls.

use std::cell::RefCell;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::l10n;
use crate::layout::{Gap, gap};

pub(super) struct MessageLog {
    root: gtk::Box,
    view: gtk::TextView,
    search: gtk::SearchBar,
    text: RefCell<String>,
}

impl MessageLog {
    pub(super) fn new() -> Self {
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_monospace(true);
        view.set_top_margin(gap(Gap::Sm));
        view.set_bottom_margin(gap(Gap::Sm));
        view.set_left_margin(gap(Gap::Xl));
        view.set_right_margin(gap(Gap::Xl));
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .overlay_scrolling(false)
            .vexpand(true)
            .child(&view)
            .build();
        scroller.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_messages_a11y",
        ))]);

        let search = gtk::SearchBar::new();
        search.set_show_close_button(true);
        let entry = gtk::SearchEntry::new();
        let name = l10n::t("tabs.assist_find");
        entry.set_placeholder_text(Some(name));
        entry.update_property(&[gtk::accessible::Property::Label(name)]);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
        controls.append(&entry);
        for (direction, icon, key) in [
            (Direction::Previous, "go-up-symbolic", "tabs.assist_prev"),
            (Direction::Next, "go-down-symbolic", "tabs.assist_next"),
        ] {
            let button = gtk::Button::from_icon_name(icon);
            let label = l10n::t(key);
            button.set_tooltip_text(Some(label));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            let view = view.downgrade();
            let entry = entry.downgrade();
            button.connect_clicked(move |_| {
                if let (Some(view), Some(entry)) = (view.upgrade(), entry.upgrade()) {
                    find(&view, &entry.text(), direction);
                }
            });
            controls.append(&button);
        }
        search.set_child(Some(&controls));
        search.connect_entry(&entry);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&search);
        root.append(&scroller);

        entry.connect_search_changed({
            let view = view.downgrade();
            move |entry| {
                if let Some(view) = view.upgrade() {
                    find(&view, &entry.text(), Direction::First);
                }
            }
        });
        entry.connect_activate({
            let view = view.downgrade();
            move |entry| {
                if let Some(view) = view.upgrade() {
                    find(&view, &entry.text(), Direction::Next);
                }
            }
        });

        // The window routes Ctrl+F to this action on the focused widget and its ancestors.
        // Registering on the message page keeps the SQL editor and tree scopes intact.
        let action = gio::SimpleAction::new("find", None);
        action.connect_activate({
            let entry = entry.downgrade();
            let search = search.downgrade();
            move |_, _| {
                if let (Some(entry), Some(search)) = (entry.upgrade(), search.upgrade()) {
                    search.set_search_mode(true);
                    entry.grab_focus();
                }
            }
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&action);
        root.insert_action_group("sql-editor", Some(&actions));

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let search = search.downgrade();
            let view = view.downgrade();
            move |_, key, _, modifiers| {
                if key == gtk::gdk::Key::Escape
                    && modifiers
                        .intersection(gtk::accelerator_get_default_mod_mask())
                        .is_empty()
                    && let Some(search) = search.upgrade().filter(gtk::SearchBar::is_search_mode)
                {
                    search.set_search_mode(false);
                    if let Some(view) = view.upgrade() {
                        view.grab_focus();
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        });
        root.add_controller(keys);

        Self {
            root,
            view,
            search,
            text: RefCell::new(String::new()),
        }
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(super) fn owns_find_input(&self) -> bool {
        self.search.is_search_mode()
            && self.root.is_mapped()
            && self
                .root
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| focus.is_ancestor(&self.root))
    }

    pub(super) fn set_text(&self, text: &str) {
        if *self.text.borrow() != text {
            self.text.replace(text.to_owned());
            self.view.buffer().set_text(text);
        }
    }

    pub(super) fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    pub(super) fn line_count(&self) -> i32 {
        if self.text.borrow().is_empty() {
            0
        } else {
            self.view.buffer().line_count()
        }
    }
}

#[derive(Clone, Copy)]
enum Direction {
    First,
    Next,
    Previous,
}

fn find(view: &gtk::TextView, needle: &str, direction: Direction) {
    if needle.is_empty() {
        return;
    }
    let buf = view.buffer();
    let (start, end) = buf.selection_bounds().unwrap_or_else(|| {
        let caret = buf.iter_at_mark(&buf.get_insert());
        (caret, caret)
    });
    let flags = gtk::TextSearchFlags::TEXT_ONLY | gtk::TextSearchFlags::CASE_INSENSITIVE;
    let bounds = match direction {
        Direction::First => buf.start_iter().forward_search(needle, flags, None),
        Direction::Next => end
            .forward_search(needle, flags, None)
            .or_else(|| buf.start_iter().forward_search(needle, flags, None)),
        Direction::Previous => start
            .backward_search(needle, flags, None)
            .or_else(|| buf.end_iter().backward_search(needle, flags, None)),
    };
    if let Some((mut start, end)) = bounds {
        buf.select_range(&end, &start);
        view.scroll_to_iter(&mut start, 0.0, false, 0.0, 0.0);
    }
}
