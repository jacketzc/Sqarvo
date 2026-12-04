//! Resizable native modal shared by the structure-management surfaces.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::{layout, window_size};

#[derive(Clone, Copy)]
pub(crate) enum Size {
    Plan,
    Small,
    Settlement,
}

impl Size {
    fn preferred(self, m: &layout::Metrics) -> (i32, i32) {
        match self {
            Self::Plan => (m.schema_dialog_plan_width, m.schema_dialog_plan_height),
            Self::Small => (m.schema_dialog_small_width, m.schema_dialog_small_height),
            Self::Settlement => (
                m.schema_dialog_settlement_width,
                m.schema_dialog_settlement_height,
            ),
        }
    }
}

pub(crate) struct SchemaDialog {
    window: gtk::Window,
    context: gtk::Box,
    content: gtk::Box,
    start: gtk::Box,
    end: gtk::Box,
    return_focus: Rc<glib::WeakRef<gtk::Widget>>,
}

impl SchemaDialog {
    pub(crate) fn new(parent: &impl IsA<gtk::Widget>, title: &str, size: Size) -> Option<Self> {
        let owner = parent.root().and_downcast::<gtk::Window>()?;
        let metrics = layout::metrics();
        let window = gtk::Window::builder()
            .title(title)
            .transient_for(&owner)
            .destroy_with_parent(true)
            .modal(true)
            .resizable(true)
            .accessible_role(gtk::AccessibleRole::Dialog)
            .build();
        window.set_application(owner.application().as_ref());
        window.add_css_class("schema-dialog");
        if matches!(size, Size::Plan) {
            window.add_css_class("schema-dialog-plan");
        }
        set_size_limit(&window, &owner, size.preferred(&metrics));
        let return_focus = restore_focus_after_close(&window, &owner);

        let header = gtk::HeaderBar::new();
        header.add_css_class("schema-dialog-header");
        header.set_decoration_layout(Some(":close"));
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        let heading = gtk::Label::new(Some(title));
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        heading.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        heading.add_css_class("schema-dialog-title");
        header.pack_start(&heading);
        window.set_titlebar(Some(&header));

        let root = gtk::Box::new(gtk::Orientation::Vertical, metrics.schema_dialog_item_gap);
        root.set_margin_start(metrics.schema_dialog_content_padding);
        root.set_margin_end(metrics.schema_dialog_content_padding);
        root.set_margin_bottom(metrics.schema_dialog_content_padding);
        let context = gtk::Box::new(gtk::Orientation::Vertical, metrics.schema_dialog_item_gap);
        context.set_visible(false);
        root.append(&context);
        let content_gap = match size {
            Size::Plan => metrics.schema_dialog_item_gap,
            _ => metrics.schema_dialog_section_gap,
        };
        let content = gtk::Box::new(gtk::Orientation::Vertical, content_gap);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&content)
            .build();
        root.append(&scroll);

        let start = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
        let end = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
        let footer = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .activate_on_single_click(false)
            .homogeneous(true)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .column_spacing(metrics.schema_dialog_item_gap as u32)
            .row_spacing(metrics.schema_dialog_item_gap as u32)
            .focusable(false)
            .build();
        footer.add_css_class("schema-dialog-footer");
        for (group, alignment) in [(&start, gtk::Align::Start), (&end, gtk::Align::End)] {
            group.set_halign(alignment);
            let item = gtk::FlowBoxChild::new();
            item.set_focusable(false);
            item.set_child(Some(group));
            footer.insert(&item, -1);
        }
        root.append(&footer);
        window.set_child(Some(&root));
        if crate::qa::enabled() {
            record_allocations(&window, &owner, &scroll, &footer);
        }
        Some(Self {
            window,
            context,
            content,
            start,
            end,
            return_focus,
        })
    }

    pub(crate) fn window(&self) -> &gtk::Window {
        &self.window
    }

    pub(crate) fn context(&self) -> &gtk::Box {
        self.context.set_visible(true);
        &self.context
    }

    pub(crate) fn content(&self) -> &gtk::Box {
        &self.content
    }

    pub(crate) fn return_focus_to(&self, widget: &impl IsA<gtk::Widget>) {
        self.return_focus.set(Some(widget.as_ref()));
    }

    pub(crate) fn start_actions(&self) -> &gtk::Box {
        &self.start
    }

    pub(crate) fn end_actions(&self) -> &gtk::Box {
        &self.end
    }

    pub(crate) fn button(label: &str) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        button.add_css_class("schema-dialog-action");
        button.set_receives_default(false);
        button
    }

    /// Set the default, focus and Escape fallback to a closing action.
    /// Focused child widgets, including the SQL find panel, handle Escape first.
    pub(crate) fn set_cancel(&self, button: &gtk::Button) {
        self.window.set_default_widget(Some(button));
        GtkWindowExt::set_focus(&self.window, Some(button));
        let window = self.window.downgrade();
        button.connect_clicked(move |_| {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let window = self.window.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape
                && modifiers.is_empty()
                && let Some(window) = window.upgrade()
            {
                window.close();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.window.add_controller(keys);
    }

    pub(crate) fn present(&self) {
        self.window.present();
    }

    pub(crate) async fn choose(&self, accept: &gtk::Button) -> bool {
        let (send, receive) = tokio::sync::oneshot::channel();
        let send = Rc::new(RefCell::new(Some(send)));
        let window = self.window.downgrade();
        let accepted = Rc::clone(&send);
        accept.connect_clicked(move |button| {
            if button.is_sensitive()
                && let Some(sender) = accepted.take()
                && let Some(window) = window.upgrade()
            {
                window.close();
                let _ = sender.send(true);
            }
        });
        self.window.connect_unmap(move |_| {
            if let Some(sender) = send.take() {
                let _ = sender.send(false);
            }
        });
        self.present();
        receive.await.unwrap_or_default()
    }
}

fn bounded_size(owner: &gtk::Window, requested: (i32, i32)) -> (i32, i32) {
    let display = WidgetExt::display(owner);
    let work = owner
        .surface()
        .and_then(|surface| display.monitor_at_surface(&surface))
        .map(|monitor| window_size::work_area(monitor.geometry().into()));
    let inset = layout::metrics().schema_dialog_parent_margin * 2;
    let clamp = |preferred: i32, parent: i32, monitor: Option<i32>| {
        let maximum = [Some(parent), monitor]
            .into_iter()
            .flatten()
            .filter(|bound| *bound > 0)
            .min();
        maximum.map_or(preferred, |bound| preferred.min((bound - inset).max(1)))
    };
    (
        clamp(requested.0, owner.width(), work.map(|area| area.width)),
        clamp(requested.1, owner.height(), work.map(|area| area.height)),
    )
}

fn set_size_limit(window: &gtk::Window, owner: &gtk::Window, preferred: (i32, i32)) {
    let (width, height) = bounded_size(owner, preferred);
    window.set_default_size(width, height);
    // GTK updates the default dimensions after a resize. Constrain only
    // requests outside the parent/monitor bounds, preserving manual shrink.
    for property in ["default-width", "default-height"] {
        let owner = owner.downgrade();
        window.connect_notify_local(Some(property), move |window, _| {
            let Some(owner) = owner.upgrade() else { return };
            let requested = window.default_size();
            let fitted = bounded_size(&owner, requested);
            if fitted != requested {
                window.set_default_size(fitted.0, fitted.1);
            }
        });
    }
    window.connect_maximized_notify(|window| {
        if window.is_maximized() {
            window.unmaximize();
        }
    });
    window.connect_fullscreened_notify(|window| {
        if window.is_fullscreen() {
            window.unfullscreen();
        }
    });
}

fn restore_focus_after_close(
    window: &gtk::Window,
    owner: &gtk::Window,
) -> Rc<glib::WeakRef<gtk::Widget>> {
    let focus = Rc::new(glib::WeakRef::new());
    focus.set(GtkWindowExt::focus(owner).as_ref());
    window.connect_unmap({
        let focus = focus.clone();
        move |_| {
            let focus = focus.clone();
            glib::idle_add_local_once(move || {
                if let Some(widget) = focus.upgrade()
                    && widget.is_mapped()
                {
                    widget.grab_focus();
                }
            });
        }
    });
    focus
}

fn record_allocations(
    window: &gtk::Window,
    owner: &gtk::Window,
    content: &gtk::ScrolledWindow,
    footer: &gtk::FlowBox,
) {
    let owner = owner.downgrade();
    let content = content.downgrade();
    let footer = footer.downgrade();
    let pending = Rc::new(Cell::new(false));
    let record = move |window: &gtk::Window| {
        if pending.replace(true) {
            return;
        }
        let (owner, content, footer, pending) = (
            owner.clone(),
            content.clone(),
            footer.clone(),
            Rc::clone(&pending),
        );
        window.add_tick_callback(move |window, _| {
            if window.width() == 0 || window.height() == 0 {
                return glib::ControlFlow::Continue;
            }
            pending.set(false);
            if let (Some(owner), Some(content), Some(footer)) =
                (owner.upgrade(), content.upgrade(), footer.upgrade())
            {
                let sql = descendant_with_class(window.upcast_ref(), "schema-dialog-sql")
                    .map_or((0, 0), |widget| (widget.width(), widget.height()));
                eprintln!(
                    "[qa.schema-dialog] title={:?} window={}x{} parent={}x{} content={} footer={} sql={}x{}",
                    window.title().unwrap_or_default(),
                    window.width(),
                    window.height(),
                    owner.width(),
                    owner.height(),
                    content.height(),
                    footer.height(),
                    sql.0,
                    sql.1,
                );
            }
            glib::ControlFlow::Break
        });
    };
    window.connect_map(move |window| {
        record(window);
        let Some(surface) = window.surface() else {
            return;
        };
        let record = record.clone();
        let window = window.downgrade();
        surface.connect_layout(move |_, _, _| {
            if let Some(window) = window.upgrade() {
                record(&window);
            }
        });
    });
}

fn descendant_with_class(widget: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
    if widget.has_css_class(class) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = descendant_with_class(&widget, class) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}
