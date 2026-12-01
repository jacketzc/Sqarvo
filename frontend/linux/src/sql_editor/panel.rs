//! Per-document native search, replacement and logical line navigation.
use super::*;
use sourceview5::{SearchContext, SearchSettings};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Find,
    Replace,
    Line,
}

pub(super) struct Panel {
    pub container: gtk::Box,
    search: gtk::Box,
    replace: gtk::Box,
    jump: gtk::Box,
    find: gtk::Entry,
    line: gtk::Entry,
    settings: SearchSettings,
    context: SearchContext,
    feedback: gtk::Label,
    view: glib::WeakRef<sourceview5::View>,
}

fn entry(key: &'static str) -> gtk::Entry {
    let entry = gtk::Entry::builder()
        .placeholder_text(l10n::t(key))
        .hexpand(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(l10n::t(key))]);
    entry
}

fn button(key: &'static str) -> gtk::Button {
    gtk::Button::with_label(l10n::t(key))
}

impl Panel {
    pub fn new(view: &sourceview5::View, buffer: &sourceview5::Buffer) -> Rc<Self> {
        let settings = SearchSettings::new();
        settings.set_wrap_around(true);
        let context = SearchContext::new(buffer, Some(&settings));
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_halign(gtk::Align::End);
        container.set_valign(gtk::Align::Start);
        container.add_css_class("card");
        container.set_visible(false);
        let search = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let query = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let find = entry("tabs.assist_find");
        let prev = button("tabs.assist_prev");
        let next = button("tabs.assist_next");
        query.append(&find);
        query.append(&prev);
        query.append(&next);
        search.append(&query);
        let options = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        for (key, property) in [
            ("tabs.assist_case", "case-sensitive"),
            ("tabs.assist_word", "at-word-boundaries"),
            ("tabs.assist_regex", "regex-enabled"),
        ] {
            let check = gtk::CheckButton::with_label(l10n::t(key));
            check
                .bind_property("active", &settings, property)
                .sync_create()
                .build();
            options.append(&check);
        }
        search.append(&options);
        let replace = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let replacement = entry("tabs.assist_replacement");
        let once = button("tabs.assist_replace");
        let all = button("tabs.assist_all");
        replace.append(&replacement);
        replace.append(&once);
        replace.append(&all);
        let jump = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let line = entry("tabs.assist_line");
        line.set_input_purpose(gtk::InputPurpose::Digits);
        let go = button("tabs.assist_go");
        jump.append(&line);
        jump.append(&go);
        let feedback = gtk::Label::new(None);
        feedback.set_wrap(true);
        feedback.set_max_width_chars(32);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        footer.append(&feedback);
        let close = button("tabs.assist_close");
        footer.append(&close);
        container.append(&search);
        container.append(&replace);
        container.append(&jump);
        container.append(&footer);
        let panel = Rc::new(Self {
            container,
            search,
            replace,
            jump,
            find,
            line,
            settings,
            context: context.clone(),
            feedback,
            view: view.downgrade(),
        });
        let weak = Rc::downgrade(&panel);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.close()
            }
        });
        let settings = panel.settings.clone();
        panel
            .find
            .connect_changed(move |entry| settings.set_search_text(Some(entry.text().as_str())));
        for property in ["occurrences-count", "regex-error"] {
            let weak = Rc::downgrade(&panel);
            context.connect_notify_local(Some(property), move |_, _| {
                if let Some(panel) = weak.upgrade()
                    && panel.search.is_visible()
                {
                    panel.update_count();
                }
            });
        }
        for (control, forward) in [(next.clone(), true), (prev, false)] {
            let ctx = context.clone();
            let view = view.downgrade();
            control.connect_clicked(move |_| {
                let Some(view) = view.upgrade() else { return };
                let buf = view.buffer();
                let (start, end) = selection_or_caret(&buf);
                let found = if forward {
                    ctx.forward(&end)
                } else {
                    ctx.backward(&start)
                };
                if let Some((mut start, end, _)) = found {
                    buf.select_range(&end, &start);
                    view.scroll_to_iter(&mut start, 0., false, 0., 0.);
                }
            });
        }
        panel.find.connect_activate(move |_| next.emit_clicked());
        for (control, bulk) in [(all, true), (once, false)] {
            let ctx = context.clone();
            let replacement = replacement.clone();
            let weak = Rc::downgrade(&panel);
            control.connect_clicked(move |_| {
                let Some(panel) = weak.upgrade() else { return };
                if ctx.regex_error().is_some() || panel.find.text().is_empty() {
                    return;
                }
                let buffer = ctx.buffer();
                let value = replacement.text();
                let result = if bulk {
                    ctx.replace_all(&value).map(|_| ())
                } else {
                    let bounds = buffer
                        .selection_bounds()
                        .filter(|(start, end)| ctx.occurrence_position(start, end) > 0)
                        .or_else(|| {
                            ctx.forward(&buffer.iter_at_mark(&buffer.get_insert()))
                                .map(|(s, e, _)| (s, e))
                        });
                    let Some((mut start, mut end)) = bounds else {
                        return;
                    };
                    let result = ctx.replace(&mut start, &mut end, &value);
                    if result.is_ok() {
                        buffer.place_cursor(&end)
                    }
                    result
                };
                if let Err(error) = result {
                    panel.feedback.set_text(error.message());
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        go.connect_clicked(move |_| {
            let Some(panel) = weak.upgrade() else { return };
            let Some(view) = panel.view.upgrade() else {
                return;
            };
            let buffer = view.buffer();
            if let Some(mut iter) = panel
                .line
                .text()
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|n| (1..=buffer.line_count()).contains(n))
                .and_then(|n| buffer.iter_at_line(n - 1))
            {
                buffer.place_cursor(&iter);
                view.scroll_to_iter(&mut iter, 0., false, 0., 0.);
                panel.close();
            } else {
                panel.feedback.set_text(&l10n::tf(
                    "tabs.assist_invalid_line",
                    &[("max", buffer.line_count().to_string())],
                ));
            }
        });
        panel.line.connect_activate(move |_| go.emit_clicked());
        panel
    }

    fn update_count(&self) {
        let count = self.context.occurrences_count();
        let message = if let Some(error) = self.context.regex_error() {
            l10n::tf("tabs.assist_regex_error", &[("error", error.to_string())])
        } else if count < 0 {
            String::new()
        } else {
            l10n::tf("tabs.assist_count", &[("count", count.to_string())])
        };
        self.feedback.set_text(&message);
    }

    pub fn show(&self, mode: Mode) {
        self.search.set_visible(mode != Mode::Line);
        self.replace.set_visible(mode == Mode::Replace);
        self.jump.set_visible(mode == Mode::Line);
        self.container.set_visible(true);
        self.feedback.set_text("");
        if mode == Mode::Line {
            self.settings.set_search_text(None);
            self.line.grab_focus();
            self.line.select_region(0, -1);
        } else {
            self.settings
                .set_search_text(Some(self.find.text().as_str()));
            self.update_count();
            self.find.grab_focus();
            self.find.select_region(0, -1);
        }
    }

    pub fn message(&self, text: &str) {
        self.search.set_visible(false);
        self.settings.set_search_text(None);
        self.replace.set_visible(false);
        self.jump.set_visible(false);
        self.container.set_visible(true);
        self.feedback.set_text(text);
    }

    pub fn close(&self) {
        self.settings.set_search_text(None);
        self.container.set_visible(false);
        if let Some(view) = self.view.upgrade() {
            view.grab_focus();
        }
    }

    pub fn bind_keys(self: &Rc<Self>, overlay: &gtk::Overlay, preedit: Rc<Cell<bool>>) {
        let keys = gtk::EventControllerKey::new();
        // Bubble on the overlay gives composing entries first use of Escape.
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(panel) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if preedit.get() {
                return glib::Propagation::Proceed;
            }
            let mods = mods & gtk::accelerator_get_default_mod_mask();
            let ctrl = gdk::ModifierType::CONTROL_MASK;
            if mods.is_empty() && key == gdk::Key::Escape && panel.container.is_visible() {
                panel.close();
            } else if mods == (ctrl | gdk::ModifierType::ALT_MASK) && key == gdk::Key::f {
                panel.show(Mode::Find)
            } else if mods == ctrl
                && key == gdk::Key::h
                && panel.view.upgrade().is_some_and(|v| v.is_editable())
            {
                panel.show(Mode::Replace)
            } else if mods == ctrl && key == gdk::Key::g {
                panel.show(Mode::Line)
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        overlay.add_controller(keys);
    }
}
