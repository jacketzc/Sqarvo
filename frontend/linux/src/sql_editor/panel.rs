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
    advanced: gtk::ToggleButton,
    find: gtk::Entry,
    line: gtk::Entry,
    settings: SearchSettings,
    context: SearchContext,
    count: gtk::Label,
    notice: gtk::Label,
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

fn configure_icon(control: &(impl IsA<gtk::Widget> + IsA<gtk::Accessible>), key: &'static str) {
    let label = l10n::t(key);
    control.add_css_class("flat");
    control.add_css_class("sql-find-icon");
    control.set_tooltip_text(Some(label));
    control.update_property(&[gtk::accessible::Property::Label(label)]);
}

fn icon_button(icon: &str, key: &'static str) -> gtk::Button {
    let control = gtk::Button::from_icon_name(icon);
    configure_icon(&control, key);
    control
}

impl Panel {
    pub fn new(view: &sourceview5::View, buffer: &sourceview5::Buffer) -> Rc<Self> {
        let settings = SearchSettings::new();
        settings.set_wrap_around(true);
        let context = SearchContext::new(buffer, Some(&settings));
        // The density switch remaps the standard gaps of the existing widget tree.
        let spacing = gap(Gap::Xs);
        let container = gtk::Box::new(gtk::Orientation::Vertical, spacing);
        container.set_halign(gtk::Align::End);
        container.set_valign(gtk::Align::Start);
        container.set_margin_top(gap(Gap::Md));
        container.set_margin_end(gap(Gap::Md));
        container.add_css_class("card");
        container.add_css_class("sql-find-panel");
        container.set_visible(false);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        let search = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        search.set_hexpand(true);
        let advanced = gtk::ToggleButton::builder()
            .icon_name("pan-end-symbolic")
            .build();
        configure_icon(&advanced, "tabs.assist_advanced");
        let find = entry("tabs.assist_find");
        let count = gtk::Label::new(None);
        count.set_ellipsize(pango::EllipsizeMode::End);
        count.set_max_width_chars(32);
        count.add_css_class("dim-label");
        count.add_css_class("caption");
        let prev = icon_button("go-up-symbolic", "tabs.assist_prev");
        let next = icon_button("go-down-symbolic", "tabs.assist_next");
        search.append(&advanced);
        search.append(&find);
        search.append(&count);
        search.append(&prev);
        search.append(&next);
        let options = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        options.set_visible(false);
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
        advanced.connect_toggled({
            let options = options.downgrade();
            move |control| {
                if let Some(options) = options.upgrade() {
                    options.set_visible(control.is_active());
                }
                control.set_icon_name(if control.is_active() {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                });
            }
        });
        let replace = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        let replacement = entry("tabs.assist_replacement");
        let once = button("tabs.assist_replace");
        let all = button("tabs.assist_all");
        replace.append(&replacement);
        replace.append(&once);
        replace.append(&all);
        let jump = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        jump.set_hexpand(true);
        let line = entry("tabs.assist_line");
        line.set_input_purpose(gtk::InputPurpose::Digits);
        let go = button("tabs.assist_go");
        jump.append(&line);
        jump.append(&go);
        let notice = gtk::Label::new(None);
        notice.set_wrap(true);
        notice.set_max_width_chars(32);
        notice.set_visible(false);
        let close = icon_button("window-close-symbolic", "tabs.assist_close");
        header.append(&search);
        header.append(&jump);
        header.append(&close);
        container.append(&header);
        container.append(&options);
        container.append(&replace);
        container.append(&notice);
        let panel = Rc::new(Self {
            container,
            search,
            replace,
            jump,
            advanced,
            find,
            line,
            settings,
            context: context.clone(),
            count,
            notice,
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
                    panel.show_notice(error.message());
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
                panel.show_notice(&l10n::tf(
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
        self.count.set_text(&message);
        self.count
            .set_tooltip_text((!message.is_empty()).then_some(&message));
    }

    fn show_notice(&self, text: &str) {
        self.notice.set_text(text);
        self.notice.set_visible(!text.is_empty());
    }

    pub fn qa_dimensions(&self) -> String {
        let (top, end, height) = self
            .container
            .parent()
            .filter(|_| self.container.is_mapped())
            .and_then(|overlay| {
                let panel = self.container.compute_bounds(&overlay)?;
                let end = if self.container.direction() == gtk::TextDirection::Rtl {
                    panel.x()
                } else {
                    overlay.width() as f32 - panel.x() - panel.width()
                };
                Some((panel.y(), end, panel.height()))
            })
            .unwrap_or_default();
        format!("find_top={top:.0} find_end={end:.0} find_height={height:.0}")
    }

    fn focus_or_open_find(&self) {
        if self.container.is_visible() && self.search.is_visible() {
            self.find.grab_focus();
        } else {
            self.show(Mode::Find);
        }
    }

    /// The editor overlay handles Escape itself when it owns the focus. A
    /// focused result or toolbar can still dismiss this panel via the page.
    pub fn dismiss_unfocused(&self) -> bool {
        if !self.container.is_visible() {
            return false;
        }
        let Some(overlay) = self.container.parent() else {
            return false;
        };
        if overlay
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| contains_focus(&overlay, &focus))
        {
            return false;
        }
        self.close();
        true
    }

    pub fn show(&self, mode: Mode) {
        if !self.container.is_visible() || !self.search.is_visible() || mode == Mode::Line {
            self.advanced.set_active(false);
        }
        self.search.set_visible(mode != Mode::Line);
        self.replace.set_visible(mode == Mode::Replace);
        self.jump.set_visible(mode == Mode::Line);
        self.container.set_visible(true);
        self.show_notice("");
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
        self.advanced.set_active(false);
        self.search.set_visible(false);
        self.settings.set_search_text(None);
        self.replace.set_visible(false);
        self.jump.set_visible(false);
        self.container.set_visible(true);
        self.show_notice(text);
    }

    pub fn close(&self) {
        self.settings.set_search_text(None);
        self.container.set_visible(false);
        if let Some(view) = self.view.upgrade() {
            view.grab_focus();
        }
    }

    pub fn bind_keys(self: &Rc<Self>, overlay: &gtk::Overlay, preedit: Rc<Cell<bool>>) {
        // GtkApplication handles its window accelerator before local key bubbling.
        // Put the action on the two focus paths where the editor owns Ctrl+F.
        let find = gio::SimpleAction::new("find", None);
        let find_preedit = preedit.clone();
        let weak = Rc::downgrade(self);
        find.connect_activate(move |_, _| {
            if !find_preedit.get()
                && let Some(panel) = weak.upgrade()
            {
                panel.focus_or_open_find();
            }
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&find);
        self.container
            .insert_action_group("sql-editor", Some(&actions));
        if let Some(view) = self.view.upgrade() {
            view.insert_action_group("sql-editor", Some(&actions));
        }

        let keys = gtk::EventControllerKey::new();
        // Bubble on the overlay gives composing entries first use of Escape.
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(panel) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let mods = mods & gtk::accelerator_get_default_mod_mask();
            let ctrl = gdk::ModifierType::CONTROL_MASK;
            if mods == ctrl
                && key == gdk::Key::f
                && panel
                    .container
                    .root()
                    .and_then(|root| root.focus())
                    .is_some_and(|focus| focus.activate_action(FIND_ACTION, None).is_ok())
            {
                return glib::Propagation::Stop;
            }
            if preedit.get() {
                return glib::Propagation::Proceed;
            }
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

fn contains_focus(region: &impl IsA<gtk::Widget>, focus: &gtk::Widget) -> bool {
    focus == region.as_ref() || focus.is_ancestor(region)
}
