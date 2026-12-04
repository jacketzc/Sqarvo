//! Allocation and input routing for native vertical workspace splitters.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, graphene};

use crate::layout::metrics;

#[derive(Clone, Copy)]
enum Workspace {
    Query,
    Design,
}

impl Workspace {
    fn default_ratio(self) -> f64 {
        let metrics = metrics();
        match self {
            Self::Query => metrics.query_editor_ratio,
            Self::Design => f64::from(metrics.design_split_list_percent) / 100.0,
        }
    }

    fn minimums(self) -> (i32, i32) {
        let m = metrics();
        match self {
            Self::Query => (m.query_editor_min_height, m.query_results_min_height),
            Self::Design => (
                m.table_grid_header_height + m.table_grid_row_height + m.table_top_height,
                m.table_top_height + m.table_grid_row_height,
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Allocation {
    width: i32,
    height: i32,
    usable: i32,
}

#[derive(Clone, Copy)]
struct Adjustment {
    allocation: Allocation,
    position: i32,
}

#[derive(Clone, Copy)]
struct Click {
    x: f64,
    y: f64,
    time: u32,
}

impl Click {
    fn within(self, point: (f64, f64), distance: f64) -> bool {
        (self.x - point.0).abs() <= distance && (self.y - point.1).abs() <= distance
    }
}

#[derive(Clone, Copy)]
struct Press {
    adjustment: Adjustment,
    click: Click,
    click_candidate: bool,
}

/// Each pane owns a user preference and derives its effective position from the current allocation.
pub(crate) struct WorkspaceSplit {
    paned: gtk::Paned,
    workspace: Workspace,
    preferred: Cell<f64>,
    pointer: Cell<Option<Press>>,
    last_click: Cell<Option<Click>>,
    keyboard: Cell<Option<Adjustment>>,
    apply_pending: Cell<bool>,
    writes: Cell<u32>,
}

impl WorkspaceSplit {
    pub(super) fn new(paned: gtk::Paned) -> Rc<Self> {
        Self::with_workspace(paned, Workspace::Query)
    }

    pub(crate) fn for_design(paned: gtk::Paned) -> Rc<Self> {
        Self::with_workspace(paned, Workspace::Design)
    }

    /// View data preview uses the same pane allocation and reset as a query workspace.
    pub(crate) fn for_view_preview(paned: gtk::Paned) -> Rc<Self> {
        Self::new(paned)
    }

    fn with_workspace(paned: gtk::Paned, workspace: Workspace) -> Rc<Self> {
        let split = Rc::new(Self {
            paned,
            workspace,
            preferred: Cell::new(workspace.default_ratio()),
            pointer: Cell::new(None),
            last_click: Cell::new(None),
            keyboard: Cell::new(None),
            apply_pending: Cell::new(false),
            writes: Cell::new(0),
        });
        split.connect_input();
        split
    }

    pub(super) fn has_focus(&self) -> bool {
        self.paned.has_focus()
    }

    pub(crate) fn layout_changed(self: &Rc<Self>) {
        self.pointer.set(None);
        self.last_click.set(None);
        self.keyboard.set(None);
        self.schedule_apply();
    }

    fn connect_input(self: &Rc<Self>) {
        let controller = gtk::EventControllerLegacy::new();
        controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        controller.connect_event(move |_, event| {
            if let Some(split) = weak.upgrade() {
                if split.reset_with_key(event) {
                    return glib::Propagation::Stop;
                }
                split.observe_pointer(event);
            }
            glib::Propagation::Proceed
        });

        // Capture at the window while this tab is mapped. A click outside the query page
        // breaks a pending double-click, and a hidden tab cannot accept a stale release.
        let weak = Rc::downgrade(self);
        let observer = controller.clone();
        self.paned.connect_map(move |paned| {
            if let Some(native) = paned.native() {
                native.add_controller(observer.clone());
            }
            if let Some(split) = weak.upgrade() {
                split.layout_changed();
            }
        });
        let weak = Rc::downgrade(self);
        self.paned.connect_unmap(move |_| {
            if let Some(widget) = controller.widget() {
                widget.remove_controller(&controller);
            }
            if let Some(split) = weak.upgrade() {
                split.layout_changed();
            }
        });

        let weak = Rc::downgrade(self);
        self.paned.connect_max_position_notify(move |_| {
            if let Some(split) = weak.upgrade() {
                split.layout_changed();
            }
        });
        let weak = Rc::downgrade(self);
        self.paned.connect_has_focus_notify(move |paned| {
            if let Some(split) = weak.upgrade() {
                if paned.has_focus() {
                    split.keyboard.set(split.adjustment());
                } else if split.keyboard.take().is_some() {
                    split.schedule_apply();
                }
            }
        });

        // Observe GTK's native actions before their default handlers. GTK moves the handle
        // and manages focus, including Escape to discard a keyboard preview.
        let weak = Rc::downgrade(self);
        self.paned.connect_accept_position(move |_| {
            if let Some(split) = weak.upgrade() {
                split.accept_keyboard();
            }
            false
        });
        let weak = Rc::downgrade(self);
        self.paned.connect_cancel_position(move |_| {
            if let Some(split) = weak.upgrade() {
                split.keyboard.set(None);
                split.schedule_apply();
            }
            false
        });
        let weak = Rc::downgrade(self);
        self.paned.connect_toggle_handle_focus(move |_| {
            if let Some(split) = weak.upgrade() {
                split.accept_keyboard();
            }
            false
        });
        let weak = Rc::downgrade(self);
        self.paned.connect_cycle_handle_focus(move |paned, _| {
            if let Some(split) = weak.upgrade()
                && paned.has_focus()
            {
                split.accept_keyboard();
            }
            false
        });
    }

    fn reset_with_key(&self, event: &gdk::Event) -> bool {
        // GtkPaned installs its own keyboard bindings. Observe the design reset
        // from the window capture phase, before those bindings get the chord.
        if matches!(self.workspace, Workspace::Design)
            && self.paned.has_focus()
            && event.event_type() == gdk::EventType::KeyPress
            && event
                .downcast_ref::<gdk::KeyEvent>()
                .is_some_and(|key| key.keyval() == gdk::Key::Home)
            && event.modifier_state() & gtk::accelerator_get_default_mod_mask()
                == gdk::ModifierType::CONTROL_MASK
        {
            self.keyboard.set(None);
            self.save(self.workspace.default_ratio());
            self.apply();
            self.keyboard.set(self.adjustment());
            true
        } else {
            false
        }
    }

    fn allocation(&self) -> Option<Allocation> {
        let width = self.paned.width();
        let height = self.paned.height();
        // With shrink allowed on both children, GTK's maximum is the actual content
        // height minus the native handle. It accounts for CSS, including density changes.
        let usable = self.paned.max_position();
        (self.paned.is_mapped()
            && self.paned.start_child().is_some_and(|w| w.is_visible())
            && self.paned.end_child().is_some_and(|w| w.is_visible())
            && width > 0
            && usable > 0
            && usable < height)
            .then_some(Allocation {
                width,
                height,
                usable,
            })
    }

    fn adjustment(&self) -> Option<Adjustment> {
        Some(Adjustment {
            allocation: self.allocation()?,
            position: self.paned.position(),
        })
    }

    fn schedule_apply(self: &Rc<Self>) {
        if self.apply_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(split) = weak.upgrade() {
                split.apply_pending.set(false);
                split.apply();
            }
        });
    }

    fn limits(&self, allocation: Allocation) -> (i32, i32) {
        let (start, end) = self.workspace.minimums();
        // The density minima are soft when the combined requests exceed the available
        // workspace. Keep both children available, then restore the original proportion.
        let half = allocation.usable / 2;
        let min = start.min(half);
        let max = allocation.usable - end.min(half);
        if allocation.usable >= start + end {
            (start, allocation.usable - end)
        } else {
            (min, max)
        }
    }

    fn target(&self, allocation: Allocation) -> i32 {
        let (min, max) = self.limits(allocation);
        ((f64::from(allocation.usable) * self.preferred.get()).round() as i32).clamp(min, max)
    }

    fn apply(&self) {
        let Some(allocation) = self.allocation() else {
            return;
        };
        if self.pointer.get().is_some() || self.keyboard.get().is_some() {
            return;
        }
        let target = self.target(allocation);
        if self.paned.position() != target {
            self.paned.set_position(target);
        }
    }

    fn save(&self, ratio: f64) {
        if self.preferred.replace(ratio) != ratio {
            self.writes.set(self.writes.get().saturating_add(1));
        }
    }

    fn accept_keyboard(self: &Rc<Self>) {
        if let Some(before) = self.keyboard.take()
            && let Some(after) = self.adjustment()
            && self.paned.has_focus()
        {
            self.save_adjustment(before, after);
        }
        self.schedule_apply();
    }

    fn save_adjustment(&self, before: Adjustment, after: Adjustment) -> bool {
        if before.allocation != after.allocation || before.position == after.position {
            return false;
        }
        self.save(f64::from(after.position) / f64::from(after.allocation.usable));
        true
    }

    fn handle_gap(&self, relative_to: &gtk::Widget) -> Option<graphene::Rect> {
        let editor = self.paned.start_child()?.compute_bounds(relative_to)?;
        let results = self.paned.end_child()?.compute_bounds(relative_to)?;
        let left = editor.x().max(results.x());
        let right = (editor.x() + editor.width()).min(results.x() + results.width());
        let top = editor.y() + editor.height();
        (right > left && results.y() > top)
            .then(|| graphene::Rect::new(left, top, right - left, results.y() - top))
    }

    fn in_handle(&self, event: &gdk::Event, (x, y): (f64, f64)) -> bool {
        let Some(native) = self.paned.native() else {
            return false;
        };
        if native.surface() != event.surface() {
            return false;
        }
        let (tx, ty) = native.surface_transform();
        let point = graphene::Point::new((x - tx) as f32, (y - ty) as f32);
        self.handle_gap(native.upcast_ref::<gtk::Widget>())
            .is_some_and(|gap| gap.contains_point(&point))
    }

    fn observe_pointer(self: &Rc<Self>, event: &gdk::Event) {
        let Some(adjustment) = self.adjustment() else {
            return;
        };
        let settings = gtk::prelude::WidgetExt::settings(&self.paned);
        let distance = f64::from(settings.gtk_double_click_distance());
        match event.event_type() {
            gdk::EventType::GrabBroken => self.layout_changed(),
            gdk::EventType::MotionNotify => {
                if let Some(mut press) = self.pointer.get()
                    && let Some(point) = event.position()
                    && !press.click.within(point, distance)
                {
                    press.click_candidate = false;
                    self.pointer.set(Some(press));
                }
            }
            gdk::EventType::ButtonPress => {
                if let Some(button) = event.downcast_ref::<gdk::ButtonEvent>()
                    && button.button() == 1
                    && let Some((x, y)) = event.position()
                    && self.in_handle(event, (x, y))
                {
                    self.keyboard.set(None);
                    self.pointer.set(Some(Press {
                        adjustment,
                        click: Click {
                            x,
                            y,
                            time: event.time(),
                        },
                        click_candidate: true,
                    }));
                } else {
                    self.last_click.set(None);
                }
            }
            gdk::EventType::ButtonRelease
                if event
                    .downcast_ref::<gdk::ButtonEvent>()
                    .is_some_and(|button| button.button() == 1) =>
            {
                self.finish_pointer(
                    event,
                    adjustment,
                    distance,
                    settings.gtk_double_click_time() as u32,
                );
            }
            _ => {}
        }
    }

    fn finish_pointer(
        self: &Rc<Self>,
        event: &gdk::Event,
        adjustment: Adjustment,
        distance: f64,
        time_limit: u32,
    ) {
        let press = self.pointer.take();
        let last_click = self.last_click.take();
        if let Some(press) = press
            && press.adjustment.allocation == adjustment.allocation
            && !self.save_adjustment(press.adjustment, adjustment)
            && press.click_candidate
            && let Some(point) = event.position()
            && press.click.within(point, distance)
            && self.in_handle(event, point)
        {
            if last_click.is_some_and(|last| {
                press.click.time.wrapping_sub(last.time) <= time_limit
                    && last.within((press.click.x, press.click.y), distance)
            }) {
                self.save(self.workspace.default_ratio());
            } else {
                self.last_click.set(Some(press.click));
            }
        }
        self.schedule_apply();
    }

    pub(crate) fn qa_probe(&self) -> String {
        let (usable, min, max, target) = self.allocation().map_or((0, 0, 0, 0), |allocation| {
            let (min, max) = self.limits(allocation);
            (allocation.usable, min, max, self.target(allocation))
        });
        let (surface_x, surface_y) = self.surface_anchor().unwrap_or((-1, -1));
        format!(
            "preferred={:.6} position={} usable={usable} min={min} max={max} target={target} writes={} surface_x={surface_x} surface_y={surface_y}",
            self.preferred.get(),
            self.paned.position(),
            self.writes.get()
        )
    }

    fn surface_anchor(&self) -> Option<(i32, i32)> {
        self.allocation()?;
        // GtkPaned can notify the new position a frame before allocating its children.
        // Only report an input point when the public geometry reflects that position.
        let editor = self.paned.start_child()?.compute_bounds(&self.paned)?;
        if (editor.y() + editor.height()).round() as i32 != self.paned.position() {
            return None;
        }
        let native = self.paned.native()?;
        let gap = self.handle_gap(native.upcast_ref::<gtk::Widget>())?;
        let (tx, ty) = native.surface_transform();
        Some((
            (f64::from(gap.x() + gap.width() / 2.0) + tx).floor() as i32,
            (f64::from(gap.y() + gap.height() / 2.0) + ty).floor() as i32,
        ))
    }
}
