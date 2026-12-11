//! Logical selection for a single table workspace, with a native row-selection projection.

use super::{DataPage, DataState};
use gtk::{gdk, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_WORKSPACE: AtomicU64 = AtomicU64::new(1);

/// Selection mode exposed to the status bar and table commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionMode {
    #[default]
    None,
    Cells,
    Rows,
}

pub(crate) use crate::table_data::history::RowId;

/// Stable field slot within the schema of a loaded page, including hidden fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct FieldId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Point {
    row: RowId,
    field: Option<FieldId>,
}

impl Point {
    fn mode(self) -> SelectionMode {
        if self.field.is_some() {
            SelectionMode::Cells
        } else {
            SelectionMode::Rows
        }
    }
}

/// A target bound to the workspace, table/session's loaded page and field layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridTarget {
    scope: Scope,
    point: Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    workspace: u64,
    page: u64,
    layout: u64,
}

/// Current grid editor guard. The row's incarnation and its draft/loaded role must
/// still match when a full editor applies its input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct EditTarget {
    target: GridTarget,
    insert: bool,
    view_epoch: u64,
}

/// A rectangle in visible-column order, resolved in the current page only.
pub(crate) struct CellRange {
    pub(crate) rows: Range<usize>,
    pub(crate) columns: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GridCommandStamp {
    scope: Scope,
    selection: u64,
    view: u64,
}

#[derive(Clone, Copy)]
struct Rectangle {
    first: Point,
    last: Point,
}

impl Rectangle {
    fn new(a: Point, b: Point) -> Self {
        Self {
            first: Point {
                row: a.row.min(b.row),
                field: a.field.min(b.field),
            },
            last: Point {
                row: a.row.max(b.row),
                field: a.field.max(b.field),
            },
        }
    }

    fn contains(self, point: Point) -> bool {
        point.mode() == self.first.mode()
            && (self.first.row..=self.last.row).contains(&point.row)
            && (self.first.field..=self.last.field).contains(&point.field)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Selection {
    // Ctrl toggles are exceptions to a single range. Ctrl+A/Shift/drag do not
    // allocate an entry for every selected cell of a wide page.
    area: Option<Rectangle>,
    toggles: BTreeSet<Point>,
    anchor: Option<Point>,
    focus: Option<Point>,
}

impl Selection {
    fn contains(&self, point: Point) -> bool {
        self.area.is_some_and(|area| area.contains(point)) ^ self.toggles.contains(&point)
    }

    fn mode(&self) -> SelectionMode {
        self.focus.map_or(SelectionMode::None, Point::mode)
    }
}

#[derive(Clone, Copy)]
struct Press {
    id: u64,
    target: GridTarget,
    origin: (f64, f64),
    pointer: (f64, f64),
    can_double_click: bool,
    dragging: bool,
}

pub(crate) struct GridSelection {
    scope: Scope,
    next_row: u64,
    rows: Vec<RowId>,
    fields: Vec<FieldId>,
    selection: Selection,
    revision: u64,
    view_epoch: u64,
    // This map is the factory's current hit-test/paint adapter. Logical state
    // contains only stable identities and never refers to a recycled widget.
    bound: HashMap<gtk::Widget, Point>,
    frame_updates: Rc<RefCell<HashSet<gtk::Widget>>>,
    press: Option<Press>,
    next_press: u64,
    last_click: Option<GridTarget>,
}

impl Default for GridSelection {
    fn default() -> Self {
        Self {
            scope: Scope {
                workspace: NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed),
                page: 0,
                layout: 0,
            },
            next_row: 0,
            rows: Vec::new(),
            fields: Vec::new(),
            selection: Selection::default(),
            revision: 0,
            view_epoch: 0,
            bound: HashMap::new(),
            frame_updates: Rc::default(),
            press: None,
            next_press: 0,
            last_click: None,
        }
    }
}

impl GridSelection {
    fn target(&self, point: Point) -> GridTarget {
        GridTarget {
            scope: self.scope,
            point,
        }
    }

    fn point_at(&self, row: usize, field: Option<usize>) -> Option<Point> {
        Some(Point {
            row: *self.rows.get(row)?,
            field: field.map(FieldId),
        })
    }

    pub(crate) fn resolve(&self, target: GridTarget) -> Option<(usize, Option<usize>)> {
        if target.scope != self.scope {
            return None;
        }
        Some((
            self.rows.binary_search(&target.point.row).ok()?,
            target.point.field.map(|field| field.0),
        ))
    }

    fn row_range(&self, area: Rectangle) -> Range<usize> {
        self.rows.partition_point(|row| *row < area.first.row)
            ..self.rows.partition_point(|row| *row <= area.last.row)
    }

    fn fields_in(&self, area: Rectangle) -> &[FieldId] {
        let (Some(first), Some(last)) = (area.first.field, area.last.field) else {
            return &[];
        };
        &self.fields[self.fields.partition_point(|field| *field < first)
            ..self.fields.partition_point(|field| *field <= last)]
    }

    fn count(&self) -> usize {
        let mut count = self.selection.area.map_or(0, |area| {
            let columns = if area.first.field.is_some() {
                self.fields_in(area).len()
            } else {
                1
            };
            self.row_range(area).len() * columns
        });
        for point in &self.selection.toggles {
            if self
                .selection
                .area
                .is_some_and(|area| area.contains(*point))
            {
                count -= 1;
            } else {
                count += 1;
            }
        }
        count
    }

    fn first(&self) -> Option<Point> {
        let added = self
            .selection
            .toggles
            .iter()
            .copied()
            .find(|point| self.selection.contains(*point));
        let Some(area) = self.selection.area else {
            return added;
        };
        for row in &self.rows[self.row_range(area)] {
            let fields = self.fields_in(area);
            let base = if area.first.field.is_some() {
                fields.iter().find_map(|field| {
                    let point = Point {
                        row: *row,
                        field: Some(*field),
                    };
                    self.selection.contains(point).then_some(point)
                })
            } else {
                let point = Point {
                    row: *row,
                    field: None,
                };
                self.selection.contains(point).then_some(point)
            };
            if let Some(base) = base {
                return Some(added.map_or(base, |other| other.min(base)));
            }
        }
        added
    }

    fn repair_focus(&mut self, preferred: Option<Point>) {
        self.selection.focus = preferred
            .filter(|point| self.selection.contains(*point))
            .or_else(|| self.first());
        if self
            .selection
            .anchor
            .is_some_and(|point| !self.selection.contains(point))
        {
            self.selection.anchor = self.selection.focus;
        }
        if self.selection.focus.is_none() {
            self.selection = Selection::default();
        }
    }

    fn range(&mut self, first: Point, last: Point) {
        self.selection = Selection {
            area: Some(Rectangle::new(first, last)),
            anchor: Some(first),
            focus: Some(last),
            ..Selection::default()
        };
    }

    fn choose(&mut self, point: Point, modifiers: gdk::ModifierType) {
        if self.selection.mode() != point.mode() {
            self.selection = Selection::default();
        }
        if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            self.range(self.selection.anchor.unwrap_or(point), point);
        } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
            if !self.selection.toggles.remove(&point) {
                self.selection.toggles.insert(point);
            }
            if self.selection.contains(point) {
                self.selection.anchor = Some(point);
            }
            self.repair_focus(Some(point));
        } else {
            self.range(point, point);
        }
    }

    pub(crate) fn selected_rows(&self) -> impl Iterator<Item = usize> + '_ {
        let rows = if self.selection.mode() == SelectionMode::Rows {
            self.rows.as_slice()
        } else {
            &[]
        };
        rows.iter().enumerate().filter_map(|(index, row)| {
            self.selection
                .contains(Point {
                    row: *row,
                    field: None,
                })
                .then_some(index)
        })
    }
}

impl GridSelection {
    pub(crate) fn navigate(
        &mut self,
        key: gdk::Key,
        modifiers: gdk::ModifierType,
    ) -> Result<Option<(u32, Option<usize>)>, ()> {
        let focus = self.selection.focus;
        let mut scroll_to = None;
        match key {
            gdk::Key::Escape if focus.is_some() => self.selection = Selection::default(),
            gdk::Key::a | gdk::Key::A if modifiers.contains(gdk::ModifierType::CONTROL_MASK) => {
                let (Some(first), Some(last)) = (self.rows.first(), self.rows.last()) else {
                    return Ok(None);
                };
                let (field_first, field_last) = if self.selection.mode() == SelectionMode::Rows {
                    (None, None)
                } else {
                    (self.fields.first().copied(), self.fields.last().copied())
                };
                let first = Point {
                    row: *first,
                    field: field_first,
                };
                let last = Point {
                    row: *last,
                    field: field_last,
                };
                self.range(first, last);
                self.repair_focus(focus.or(Some(first)));
                self.selection.anchor = self.selection.focus;
            }
            gdk::Key::Up | gdk::Key::Down | gdk::Key::Left | gdk::Key::Right
                if !modifiers.contains(gdk::ModifierType::CONTROL_MASK) =>
            {
                let Some(first) = self.rows.first().copied() else {
                    return Ok(None);
                };
                let start = focus.unwrap_or(Point {
                    row: first,
                    field: self.fields.first().copied(),
                });
                let row = self.rows.binary_search(&start.row).unwrap_or(0);
                let row = match (focus, key) {
                    (Some(_), gdk::Key::Up) => row.saturating_sub(1),
                    (Some(_), gdk::Key::Down) => (row + 1).min(self.rows.len() - 1),
                    _ => row,
                };
                let field = start.field.and_then(|field| {
                    let index = self.fields.binary_search(&field).ok()?;
                    let index = match (focus, key) {
                        (Some(_), gdk::Key::Left) => index.saturating_sub(1),
                        (Some(_), gdk::Key::Right) => (index + 1).min(self.fields.len() - 1),
                        _ => index,
                    };
                    Some(self.fields[index])
                });
                let point = Point {
                    row: self.rows[row],
                    field,
                };
                self.choose(point, modifiers);
                scroll_to = Some((row as u32, field.map(|field| field.0)));
            }
            _ => return Err(()),
        }
        self.press = None;
        self.last_click = None;
        Ok(scroll_to)
    }

    pub(crate) fn cell_range(&self) -> Option<CellRange> {
        let selection = &self.selection;
        if selection.mode() != SelectionMode::Cells {
            return None;
        }
        // Most selections are an interval, including Ctrl+A. Only Ctrl toggles
        // need enumeration to detect holes and to trim removed edge cells.
        if selection.toggles.is_empty() {
            let area = selection.area?;
            return Some(CellRange {
                rows: self.row_range(area),
                columns: self.fields_in(area).iter().map(|field| field.0).collect(),
            });
        }
        let mut rows = BTreeSet::new();
        let mut fields = BTreeSet::new();
        let mut count = 0;
        let mut record = |point: Point| {
            if selection.contains(point)
                && let Some(field) = point.field
            {
                let row = self
                    .rows
                    .binary_search(&point.row)
                    .expect("selected row exists");
                rows.insert(row);
                fields.insert(field);
                count += 1;
            }
        };
        if let Some(area) = selection.area {
            for row in self.row_range(area) {
                for &field in self.fields_in(area) {
                    record(Point {
                        row: self.rows[row],
                        field: Some(field),
                    });
                }
            }
        }
        for &point in &selection.toggles {
            if !selection.area.is_some_and(|area| area.contains(point)) {
                record(point);
            }
        }
        let start = *rows.first()?;
        let end = *rows.last()? + 1;
        let first = self.fields.binary_search(fields.first()?).ok()?;
        let last = self.fields.binary_search(fields.last()?).ok()? + 1;
        if rows.len() != end - start
            || fields.len() != last - first
            || count != rows.len() * fields.len()
        {
            return None;
        }
        Some(CellRange {
            rows: start..end,
            columns: fields.into_iter().map(|field| field.0).collect(),
        })
    }

    pub(crate) fn reset_rows(&mut self, count: usize) {
        self.scope.page += 1;
        self.selection = Selection::default();
        self.rows.clear();
        self.next_row = 0;
        self.append_rows(count);
        self.revision += 1;
    }

    pub(crate) fn append_rows(&mut self, count: usize) {
        let end = self.next_row + count as u64;
        self.rows.extend((self.next_row + 1..=end).map(RowId));
        self.next_row = end;
    }

    pub(crate) fn remove_row(&mut self, index: usize) {
        if index >= self.rows.len() {
            return;
        }
        let id = self.rows.remove(index);
        self.selection.toggles.retain(|point| point.row != id);
        self.selection.anchor = self.selection.anchor.filter(|point| point.row != id);
        let preferred = self.selection.focus.filter(|point| point.row != id);
        self.repair_focus(preferred);
        self.revision += 1;
    }

    pub(crate) fn set_visible_fields(&mut self, fields: Vec<usize>) {
        self.fields = fields.into_iter().map(FieldId).collect();
        self.scope.layout += 1;
        if self.selection.mode() == SelectionMode::Cells {
            self.selection = Selection::default();
        }
        self.revision += 1;
    }

    pub(crate) fn import_native_rows(&mut self, selection: &gtk::Bitset) {
        let mut state = Selection::default();
        for index in 0..selection.size() as u32 {
            if let Some(point) = self.point_at(selection.nth(index) as usize, None) {
                state.toggles.insert(point);
            }
        }
        self.selection = state;
        self.repair_focus(None);
    }

    pub(crate) fn visible_fields(&self) -> Vec<usize> {
        self.fields.iter().map(|field| field.0).collect()
    }

    pub(crate) fn save_selection(&self) -> Selection {
        self.selection.clone()
    }

    pub(crate) fn restore_selection(&mut self, selection: &Selection) {
        self.selection = selection.clone();
        self.revision += 1;
    }

    pub(crate) fn clear(&mut self) {
        self.selection = Selection::default();
    }

    pub(crate) fn summary(&self) -> (SelectionMode, usize) {
        (self.selection.mode(), self.count())
    }

    pub(crate) fn detail_row(&self) -> Option<usize> {
        let point = match self.selection.mode() {
            SelectionMode::None => return None,
            SelectionMode::Cells => self.selection.focus?,
            SelectionMode::Rows => self.first()?,
        };
        self.rows.binary_search(&point.row).ok()
    }

    pub(crate) fn capture(&self, row: usize, field: Option<usize>) -> Option<GridTarget> {
        Some(self.target(self.point_at(row, field)?))
    }

    pub(crate) fn focused(&self) -> Option<GridTarget> {
        self.selection.focus.map(|point| self.target(point))
    }

    pub(crate) fn select(&mut self, target: GridTarget, modifiers: gdk::ModifierType) {
        if self.resolve(target).is_some() {
            self.choose(target.point, modifiers);
        }
    }

    pub(crate) fn selected(&self, target: GridTarget) -> bool {
        self.resolve(target).is_some() && self.selection.contains(target.point)
    }

    pub(crate) fn select_range(&mut self, start: GridTarget, end: GridTarget) -> bool {
        if self.resolve(start).is_none()
            || self.resolve(end).is_none()
            || start.point.mode() != end.point.mode()
            || (self.selection.anchor == Some(start.point)
                && self.selection.focus == Some(end.point)
                && self.selection.toggles.is_empty())
        {
            return false;
        }
        self.range(start.point, end.point);
        true
    }

    pub(crate) fn selected_row_bits(&self) -> gtk::Bitset {
        let rows = gtk::Bitset::new_empty();
        if self.selection.mode() != SelectionMode::Rows {
            return rows;
        }
        if let Some(area) = self.selection.area {
            let range = self.row_range(area);
            rows.add_range(range.start as u32, range.len() as u32);
        }
        for point in &self.selection.toggles {
            if let Ok(index) = self.rows.binary_search(&point.row)
                && !rows.remove(index as u32)
            {
                rows.add(index as u32);
            }
        }
        rows
    }

    pub(crate) fn hit(
        &self,
        grid: &gtk::ColumnView,
        x: f64,
        y: f64,
    ) -> Option<(GridTarget, gtk::Widget)> {
        let mut picked = grid.pick(x, y, gtk::PickFlags::DEFAULT)?;
        while picked != *grid {
            if let Some(target) = self.target_for_widget(&picked) {
                return Some((target, picked));
            }
            if let Some(label) = picked
                .downcast_ref::<gtk::Overlay>()
                .and_then(gtk::Overlay::child)
                && let Some(target) = self.target_for_widget(&label)
            {
                return Some((target, label));
            }
            if picked.css_name() == "cell"
                && let Some(child) = picked.first_child().and_then(grid_cell_label)
                && let Some(target) = self.target_for_widget(&child)
            {
                return Some((target, child));
            }
            picked = picked.parent()?;
        }
        None
    }

    pub(crate) fn command_stamp(&self) -> GridCommandStamp {
        GridCommandStamp {
            scope: self.scope,
            selection: self.revision,
            view: self.view_epoch,
        }
    }

    pub(crate) fn bind(&mut self, label: &gtk::Label, target: GridTarget) {
        self.bound.insert(label.clone().upcast(), target.point);
        paint(
            label.upcast_ref(),
            target.point,
            &self.selection,
            &self.frame_updates,
        );
    }

    pub(crate) fn unbind(&mut self, label: &gtk::Label) {
        self.bound.remove(label.upcast_ref::<gtk::Widget>());
        paint(
            label.upcast_ref(),
            Point {
                row: RowId(0),
                field: None,
            },
            &Selection::default(),
            &self.frame_updates,
        );
    }

    pub(crate) fn target_for_widget(&self, widget: &gtk::Widget) -> Option<GridTarget> {
        let point = self.bound.get(widget).copied()?;
        let target = self.target(point);
        self.resolve(target).map(|_| target)
    }

    pub(crate) fn widget_for_target(&self, target: GridTarget) -> Option<gtk::Widget> {
        self.resolve(target)?;
        self.bound.iter().find_map(|(widget, point)| {
            (*point == target.point && widget.is_mapped()).then(|| widget.clone())
        })
    }

    pub(crate) fn publish(&mut self) {
        self.revision += 1;
        for (widget, point) in &self.bound {
            paint(widget, *point, &self.selection, &self.frame_updates);
        }
    }
}

impl DataPage {
    pub(super) fn install_grid_selection(self: &Rc<Self>) {
        let click = gtk::GestureClick::builder()
            .button(1)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let drag = gtk::GestureDrag::builder()
            .button(1)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        self.grid.add_controller(click.clone());
        self.grid.add_controller(drag.clone());
        click.group_with(&drag);

        let page = Rc::downgrade(self);
        click.connect_pressed(move |gesture, count, x, y| {
            let Some(page) = page.upgrade() else { return };
            if !page.grid_surface_event(gesture) {
                return;
            }
            page.mixed.borrow_mut().press = None;
            page.cancel_full_on_grid_click();
            if page.inline_target().is_some() {
                if page
                    .grid
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .is_some_and(|widget| page.inline_contains(&widget))
                {
                    return;
                }
                if page.finish_inline().is_err() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    return;
                }
                // Staging invalidates the old factory child. Reacquire it at the same hit.
            }
            let Some((target, widget)) = page.grid_hit(x, y) else {
                page.mixed.borrow_mut().last_click = None;
                return;
            };
            let modifiers = gesture.current_event_state();
            let can_double_click = !modifiers.intersects(selection_modifiers());
            gesture.set_state(gtk::EventSequenceState::Claimed);
            page.focus_grid_row(&widget);
            let mut grid = page.mixed.borrow_mut();
            grid.next_press += 1;
            grid.press = Some(Press {
                id: grid.next_press,
                target,
                origin: (x, y),
                pointer: (x, y),
                can_double_click,
                dragging: false,
            });
            if count != 2
                || grid.last_click != Some(target)
                || target.point.field.is_none()
                || !can_double_click
            {
                grid.choose(target.point, modifiers);
                drop(grid);
                page.publish_selection();
            }
        });

        let page = Rc::downgrade(self);
        click.connect_released(move |_, count, x, y| {
            let Some(page) = page.upgrade() else { return };
            let press = page.mixed.borrow_mut().press.take();
            let hit = page.grid_hit(x, y).and_then(|(target, widget)| {
                let (row, field) = page.mixed.borrow().resolve(target)?;
                Some((target, widget, row, field?))
            });
            let mut state = page.mixed.borrow_mut();
            let previous = state.last_click.take();
            let Some(press) = press.filter(|press| !press.dragging) else {
                return;
            };
            if press.can_double_click
                && let Some((target, widget, row, field)) = hit
                && target == press.target
            {
                if count != 2 || previous != Some(target) {
                    // A different cell may still fall inside GTK's multi-click radius.
                    state.last_click = Some(target);
                    return;
                }
                state.choose(target.point, gdk::ModifierType::empty());
                drop(state);
                page.publish_selection();
                if let Ok(label) = widget.downcast::<gtk::Label>() {
                    page.start_grid_editor(row, field, &label);
                }
            }
        });

        let page = Rc::downgrade(self);
        drag.connect_drag_update(move |_, dx, dy| {
            if let Some(page) = page.upgrade() {
                page.update_drag(dx, dy);
            }
        });
        let page = Rc::downgrade(self);
        drag.connect_drag_end(move |_, dx, dy| {
            if let Some(page) = page.upgrade() {
                page.update_drag(dx, dy);
                // A sub-threshold release still belongs to GestureClick.
                if page
                    .mixed
                    .borrow()
                    .press
                    .is_some_and(|press| press.dragging)
                {
                    let mut state = page.mixed.borrow_mut();
                    state.press = None;
                    state.last_click = None;
                }
            }
        });
        let page = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(page) = page.upgrade() {
                page.cancel_grid_press();
            }
        });
        let page = Rc::downgrade(self);
        self.grid.connect_unmap(move |_| {
            if let Some(page) = page.upgrade() {
                page.cancel_grid_press();
                page.invalidate_row_menu();
                page.cancel_paste_read();
            }
        });
        let page = Rc::downgrade(self);
        self.root.connect_unmap(move |_| {
            if let Some(page) = page.upgrade() {
                if page.inline_target().is_some() {
                    page.edit_parked_focus.set(true);
                    page.unmount_inline(None);
                } else if page.has_active_edit() {
                    page.suspend_full_editor();
                } else {
                    page.invalidate_grid_editor();
                }
            }
        });
        let page = Rc::downgrade(self);
        self.root.connect_map(move |_| {
            if let Some(page) = page.upgrade() {
                page.schedule_edit_viewport();
                page.resume_full_editor();
                page.undo_action.set_enabled(page.undo_available());
            }
        });
        // Reconcile after layout: adjustments and factory bind signals can run
        // before GTK has given recycled rows their new positions.
        let clock_handler = Rc::new(RefCell::new(
            None::<(gdk::FrameClock, glib::SignalHandlerId)>,
        ));
        let holder = Rc::clone(&clock_handler);
        let page = Rc::downgrade(self);
        self.view_stack.connect_realize(move |stack| {
            let Some(clock) = stack.frame_clock() else {
                return;
            };
            let page = page.clone();
            let signal = clock.connect_after_paint(move |_| {
                if let Some(page) = page.upgrade()
                    && page.edit_viewport_pending.replace(false)
                {
                    page.reconcile_edit_viewport();
                }
            });
            holder.replace(Some((clock, signal)));
        });
        self.view_stack.connect_unrealize(move |_| {
            if let Some((clock, signal)) = clock_handler.take() {
                clock.disconnect(signal);
            }
        });
        for grid in [&self.grid, &self.detail_grid] {
            let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
            wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
            let page = Rc::downgrade(self);
            wheel.connect_scroll(move |_, _, _| {
                if let Some(page) = page.upgrade()
                    && page.inline_target().is_some()
                {
                    if page.inline_preediting() {
                        return glib::Propagation::Stop;
                    }
                    page.park_inline_focus();
                    page.unmount_inline(None);
                    page.schedule_edit_viewport();
                }
                glib::Propagation::Proceed
            });
            grid.add_controller(wheel);
        }
        for adjustment in [
            self.grid_scroll.hadjustment(),
            self.grid_scroll.vadjustment(),
        ] {
            let page = Rc::downgrade(self);
            adjustment.connect_value_changed(move |_| {
                if let Some(page) = page.upgrade() {
                    page.mixed.borrow_mut().last_click = None;
                    page.schedule_edit_viewport();
                    let has_menu = page.row_menu.borrow().is_some();
                    if has_menu {
                        page.invalidate_row_menu();
                    }
                }
            });
        }
        for adjustment in [
            self.detail_scroll.hadjustment(),
            self.detail_scroll.vadjustment(),
        ] {
            let page = Rc::downgrade(self);
            adjustment.connect_value_changed(move |_| {
                if let Some(page) = page.upgrade() {
                    page.schedule_edit_viewport();
                }
            });
        }

        let right_click = gtk::GestureClick::builder()
            .button(3)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let page = Rc::downgrade(self);
        right_click.connect_pressed(move |gesture, _, x, y| {
            let Some(page) = page.upgrade() else { return };
            if !page.grid_surface_event(gesture) {
                return;
            }
            let Some((target, widget)) = page.grid_hit(x, y) else {
                return;
            };
            if page.inline_target().is_some()
                && page
                    .grid
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .is_some_and(|widget| page.inline_contains(&widget))
            {
                return;
            }
            if page.guard_active_edit() {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                return;
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            page.focus_grid_row(&widget);
            {
                page.cancel_grid_press();
                let mut grid = page.mixed.borrow_mut();
                if grid.selection.contains(target.point) {
                    grid.selection.focus = Some(target.point);
                } else {
                    grid.range(target.point, target.point);
                }
            }
            page.publish_selection();
            page.show_grid_menu(x, y);
        });
        self.grid.add_controller(right_click);

        for scroll in [&self.grid_scroll, &self.detail_scroll] {
            let keys = gtk::EventControllerKey::builder()
                .propagation_phase(gtk::PropagationPhase::Capture)
                .build();
            let page = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                page.upgrade()
                    .is_some_and(|page| page.grid_key(key, modifiers))
                    .into()
            });
            scroll.add_controller(keys);
        }

        let page = Rc::downgrade(self);
        self.selection
            .connect_selection_changed(move |native, _, _| {
                if let Some(page) = page.upgrade()
                    && !page.syncing_selection.get()
                {
                    page.import_row_selection(native);
                }
            });
    }

    fn cancel_grid_press(&self) {
        let mut state = self.mixed.borrow_mut();
        state.press = None;
        state.last_click = None;
    }

    fn grid_surface_event(&self, controller: &impl IsA<gtk::EventController>) -> bool {
        controller.current_event().and_then(|event| event.surface())
            == self.grid.native().and_then(|native| native.surface())
    }

    fn focus_grid_row(&self, widget: &gtk::Widget) {
        // Focus the native item. GTK's ListTabBehavior::Item then moves Tab
        // out of this grid using the window's ordinary focus chain.
        if let Some(row) = grid_cell_frame(widget).and_then(|cell| cell.parent()) {
            self.change_selection_model(|| {
                row.grab_focus();
            });
        }
    }

    fn grid_hit(&self, x: f64, y: f64) -> Option<(GridTarget, gtk::Widget)> {
        if !self.grid.is_mapped()
            || self.detail_mode.get()
            || matches!(
                self.state.get(),
                DataState::Disconnected | DataState::Loading
            )
        {
            return None;
        }
        self.mixed.borrow().hit(&self.grid, x, y)
    }

    fn update_drag(self: &Rc<Self>, dx: f64, dy: f64) {
        let Some(mut press) = self.mixed.borrow().press else {
            return;
        };
        let (x, y) = press.origin;
        press.pointer = (x + dx, y + dy);
        if !press.dragging
            && !self.grid.drag_check_threshold(
                x as i32,
                y as i32,
                press.pointer.0 as i32,
                press.pointer.1 as i32,
            )
        {
            return;
        }
        let start = !press.dragging;
        press.dragging = true;
        self.mixed.borrow_mut().press = Some(press);
        self.extend_drag(press, press.pointer);
        if start {
            let page = Rc::downgrade(self);
            let last_frame = Cell::new(None);
            self.grid.add_tick_callback(move |_, clock| {
                let Some(page) = page.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let frame = clock.frame_time();
                let seconds = last_frame.replace(Some(frame)).map_or(0.0, |last| {
                    ((frame - last) as f64 / 1_000_000.0).clamp(0.0, 0.05)
                });
                page.drag_tick(press.id, seconds)
            });
        }
    }

    fn extend_drag(&self, press: Press, pointer: (f64, f64)) {
        let Some((target, _)) = self.grid_hit(pointer.0, pointer.1) else {
            return;
        };
        if target.scope != press.target.scope || target.point.mode() != press.target.point.mode() {
            return;
        }
        let mut state = self.mixed.borrow_mut();
        if state.selection.focus == Some(target.point)
            && state.selection.anchor == Some(press.target.point)
        {
            return;
        }
        state.range(press.target.point, target.point);
        drop(state);
        self.publish_selection();
    }

    fn drag_tick(&self, id: u64, seconds: f64) -> glib::ControlFlow {
        let Some(press) = self
            .mixed
            .borrow()
            .press
            .filter(|press| press.dragging && press.id == id)
        else {
            return glib::ControlFlow::Break;
        };
        let header_height = self
            .grid
            .first_child()
            .filter(|child| child.css_name() == "header")
            .map_or(0.0, |child| f64::from(child.height()));
        let left = 1.0;
        let top = header_height + 2.0;
        let right = f64::from(self.grid.width()) - 2.0;
        let bottom = f64::from(self.grid.height()) - 2.0;
        if right <= left || bottom <= top {
            return glib::ControlFlow::Continue;
        }
        let (x, y) = press.pointer;
        let row_drag = press.target.point.field.is_none();
        if !row_drag {
            scroll_drag_edge(&self.grid_scroll.hadjustment(), x, left, right, seconds);
        }
        scroll_drag_edge(&self.grid_scroll.vadjustment(), y, top, bottom, seconds);
        self.extend_drag(
            press,
            (
                if row_drag {
                    press.origin.0
                } else {
                    x.clamp(left, right)
                },
                y.clamp(top, bottom),
            ),
        );
        glib::ControlFlow::Continue
    }

    fn grid_key(self: &Rc<Self>, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let scroll = self.edit_scroll();
        let Some(mut widget) = scroll.root().and_then(|root| root.focus()) else {
            return false;
        };
        if modifiers.intersects(
            gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        ) {
            return false;
        }
        let control = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
        let in_input = self.inline_contains(&widget);
        if self.inline_target().is_some() && (in_input || widget == *scroll) {
            if control {
                if matches!(key, gdk::Key::s | gdk::Key::S) {
                    self.on_commit_clicked();
                    return true;
                }
                return false;
            }
            if self.inline_preediting() {
                return false;
            }
            if key == gdk::Key::Escape {
                self.cancel_active_edit();
                if !self.detail_mode() {
                    self.focus_selected_grid_cell(false);
                }
                return true;
            }
            if !matches!(
                key,
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::Tab | gdk::Key::ISO_Left_Tab
            ) {
                return false;
            }
            let Ok((row, field)) = self.finish_inline() else {
                return true;
            };
            let backwards =
                key == gdk::Key::ISO_Left_Tab || modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            if self.detail_mode() {
                if matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab) {
                    return self.advance_detail_edit(row, field, backwards);
                }
                return true;
            }
            return self.advance_edit(row, field, key, backwards);
        }
        if self.state.get() == DataState::Disconnected {
            return false;
        }
        if self.inline_target().is_some() && key == gdk::Key::Escape && !control {
            self.cancel_active_edit();
            if !self.detail_mode() {
                self.focus_selected_grid_cell(false);
            }
            return true;
        }
        if self.detail_mode() {
            if control
                && matches!(key, gdk::Key::z | gdk::Key::Z)
                && !modifiers.contains(gdk::ModifierType::SHIFT_MASK)
                && !self.has_active_edit()
            {
                self.undo_local();
                return true;
            }
            return false;
        }
        while widget != self.grid && widget != self.grid_scroll {
            if widget.is::<gtk::Editable>()
                || widget.is::<gtk::TextView>()
                || widget.is::<gtk::Popover>()
            {
                return false;
            }
            let Some(parent) = widget.parent() else {
                return false;
            };
            widget = parent;
        }
        if control {
            match key {
                gdk::Key::c | gdk::Key::C if !modifiers.contains(gdk::ModifierType::SHIFT_MASK) => {
                    return self.run_clipboard_shortcut(false);
                }
                gdk::Key::v | gdk::Key::V if !modifiers.contains(gdk::ModifierType::SHIFT_MASK) => {
                    return self.run_clipboard_shortcut(true);
                }
                gdk::Key::z | gdk::Key::Z if !modifiers.contains(gdk::ModifierType::SHIFT_MASK) => {
                    self.root.activate_action("table-edit.undo", None).ok();
                    return true;
                }
                gdk::Key::s | gdk::Key::S => {
                    self.on_commit_clicked();
                    return true;
                }
                _ => {}
            }
        }
        if !control
            && (key == gdk::Key::Menu
                || key == gdk::Key::F10 && modifiers.contains(gdk::ModifierType::SHIFT_MASK))
        {
            if let Some((x, y)) = self.keyboard_menu_point() {
                self.show_grid_menu(x, y);
                return true;
            }
            return false;
        }
        if !control && matches!(key, gdk::Key::F2 | gdk::Key::Return | gdk::Key::KP_Enter) {
            if self.inline_target().is_some() {
                self.edit_parked_focus.set(true);
                self.schedule_edit_viewport();
                return true;
            }
            self.run_grid_edit();

            return true;
        }
        let mut state = self.mixed.borrow_mut();
        let Ok(scroll_to) = state.navigate(key, modifiers) else {
            return false;
        };
        drop(state);
        self.publish_selection();
        if let Some((row, field)) = scroll_to {
            let column = field
                .and_then(|field| self.header_columns.borrow().get(field).cloned())
                .or_else(|| self.grid.columns().item(0).and_downcast());
            self.grid
                .scroll_to(row, column.as_ref(), gtk::ListScrollFlags::NONE, None);
        }
        true
    }

    pub(super) fn bind_grid_selection(&self, label: &gtk::Label, row: RowId, field: Option<usize>) {
        let mut state = self.mixed.borrow_mut();
        let point = Point {
            row,
            field: field.map(FieldId),
        };
        state.bound.insert(label.clone().upcast(), point);
        paint(
            label.upcast_ref(),
            point,
            &state.selection,
            &state.frame_updates,
        );
    }

    pub(super) fn unbind_grid_selection(&self, label: &gtk::Label) {
        let mut state = self.mixed.borrow_mut();
        state.bound.remove(label.upcast_ref::<gtk::Widget>());
        paint(
            label.upcast_ref(),
            Point {
                row: RowId(0),
                field: None,
            },
            &Selection::default(),
            &state.frame_updates,
        );
    }

    pub(super) fn allocate_grid_row(&self) -> RowId {
        let mut state = self.mixed.borrow_mut();
        state.next_row += 1;
        let row = RowId(state.next_row);
        state.rows.push(row);
        row
    }

    pub(super) fn replace_grid_page(&self) {
        self.history.clear();
        self.cancel_active_edit();
        self.change_selection_model(|| {
            let mut state = self.mixed.borrow_mut();
            state.scope.page += 1;
            state.rows.clear();
            state.selection = Selection::default();
            state.press = None;
            drop(state);
            self.store.clear();
        });
        self.publish_selection();
    }

    pub(super) fn drop_grid_draft(&self) {
        self.change_selection_model(|| {
            let mut state = self.mixed.borrow_mut();
            if let Some(row) = state.rows.pop() {
                state.selection.toggles.retain(|point| point.row != row);
                if state.selection.anchor.is_some_and(|point| point.row == row) {
                    state.selection.anchor = None;
                }
                let focus = state.selection.focus.filter(|point| point.row != row);
                state.repair_focus(focus);
            }
            state.press = None;
            drop(state);
            self.store.drop_last();
        });
        self.publish_selection();
    }

    pub(super) fn change_grid_fields(&self) {
        let fields = self
            .visible_column_indices()
            .into_iter()
            .map(FieldId)
            .collect::<Vec<_>>();
        let mut state = self.mixed.borrow_mut();
        if state.fields == fields {
            return;
        }
        state.fields = fields;
        state.scope.layout += 1;
        state.press = None;
        if state.selection.mode() == SelectionMode::Cells {
            state.selection = Selection::default();
        }
        drop(state);
        self.publish_selection();
    }

    pub(super) fn invalidate_grid_targets(&self) {
        let mut state = self.mixed.borrow_mut();
        state.scope.page += 1;
        state.selection = Selection::default();
        state.press = None;
        drop(state);
        self.publish_selection();
    }

    pub(super) fn refresh_grid_row_binding(&self, row: usize) {
        self.change_selection_model(|| self.store.notify_row(row));
        self.sync_native_rows();
        if self.detail_row.get().is_some() && self.detail_row.get() == self.grid_row_id(row) {
            self.fill_detail(row);
        }
    }

    fn change_selection_model(&self, change: impl FnOnce()) {
        let previous = self.syncing_selection.replace(true);
        change();
        self.syncing_selection.set(previous);
    }

    fn import_row_selection(&self, native: &gtk::MultiSelection) {
        if matches!(
            self.state.get(),
            DataState::Loading | DataState::Disconnected
        ) {
            self.sync_native_rows();
            return;
        }
        let mut state = self.mixed.borrow_mut();
        let selected = native.selection();
        if selected.is_empty() && state.selection.mode() != SelectionMode::Rows {
            return;
        }
        state.selection = Selection {
            toggles: state
                .rows
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(index, row)| {
                    selected
                        .contains(index as u32)
                        .then_some(Point { row, field: None })
                })
                .collect(),
            ..Selection::default()
        };
        state.repair_focus(None);
        state.selection.anchor = state.selection.focus;
        drop(state);
        self.publish_selection();
    }

    fn sync_native_rows(&self) {
        let selected = gtk::Bitset::new_empty();
        for row in self.mixed.borrow().selected_rows() {
            selected.add(row as u32);
        }
        if !selected.equals(&self.selection.selection()) {
            let mask = gtk::Bitset::new_range(0, self.selection.n_items());
            self.change_selection_model(|| {
                self.selection.set_selection(&selected, &mask);
            });
        }
    }

    fn publish_selection(&self) {
        self.cancel_paste_read();
        self.close_row_menu();
        {
            let mut state = self.mixed.borrow_mut();
            state.revision += 1;
            for (widget, point) in &state.bound {
                paint(widget, *point, &state.selection, &state.frame_updates);
            }
        }
        self.sync_native_rows();
        self.sync_selection_detail();
        self.notify_status();
    }

    pub(super) fn sync_selection_detail(&self) {
        if self.detail_mode.get() {
            if let Some(row) = self.selected_detail_row() {
                if self.detail_row.get() != self.grid_row_id(row) {
                    self.fill_detail(row);
                }
            } else {
                self.set_detail_mode(false);
            }
        }
    }

    pub(super) fn close_row_menu(&self) {
        let menu = self.row_menu.borrow_mut().take();
        if let Some(menu) = menu {
            menu.popdown();
        }
    }

    fn invalidate_row_menu(&self) {
        self.mixed.borrow_mut().revision += 1;
        self.close_row_menu();
    }

    pub(super) fn focus_grid_selection(&self) {
        let widget = {
            let state = self.mixed.borrow();
            state.selection.focus.and_then(|focus| {
                state
                    .bound
                    .iter()
                    .find(|(_, point)| **point == focus)
                    .map(|(widget, _)| widget.clone())
            })
        };
        if let Some(widget) = widget {
            self.focus_grid_row(&widget);
        } else {
            self.grid_scroll.grab_focus();
        }
    }

    fn keyboard_menu_point(&self) -> Option<(f64, f64)> {
        let state = self.mixed.borrow();
        let point = state.selection.focus?;
        let (widget, _) = state.bound.iter().find(|(_, bound)| **bound == point)?;
        let bounds = widget.compute_bounds(&self.grid)?;
        Some((
            f64::from(bounds.x() + bounds.width() / 2.0),
            f64::from(bounds.y() + bounds.height() / 2.0),
        ))
    }

    pub(super) fn grid_command_stamp(&self) -> GridCommandStamp {
        let state = self.mixed.borrow();
        GridCommandStamp {
            scope: state.scope,
            selection: state.revision,
            view: state.view_epoch,
        }
    }

    pub(super) fn selected_cell_range(&self) -> Option<CellRange> {
        self.mixed.borrow().cell_range()
    }

    pub(super) fn selected_grid_rows(&self) -> Vec<usize> {
        self.mixed.borrow().selected_rows().collect()
    }

    pub(super) fn select_grid_rows(&self, first: usize, last: usize) {
        let mut state = self.mixed.borrow_mut();
        if let (Some(first), Some(last)) = (state.point_at(first, None), state.point_at(last, None))
        {
            state.range(first, last);
        } else {
            state.selection = Selection::default();
        }
        drop(state);
        self.publish_selection();
    }

    pub(super) fn selection_summary(&self) -> (SelectionMode, usize) {
        let state = self.mixed.borrow();
        (state.selection.mode(), state.count())
    }

    pub(super) fn selected_detail_row(&self) -> Option<usize> {
        let state = self.mixed.borrow();
        let point = match state.selection.mode() {
            SelectionMode::None => return None,
            SelectionMode::Cells => state.selection.focus?,
            SelectionMode::Rows => state.first()?,
        };
        let index = state.rows.binary_search(&point.row).ok()?;
        let row = self.store.row(index)?;
        let row = row.borrow();
        (!row.removed && !row.missing).then_some(index)
    }

    pub(super) fn grid_row_id(&self, row: usize) -> Option<RowId> {
        self.mixed.borrow().rows.get(row).copied()
    }

    pub(super) fn resolve_detail_row(&self, id: RowId) -> Option<usize> {
        self.mixed.borrow().rows.binary_search(&id).ok()
    }

    pub(super) fn capture_edit_target(&self, row: usize, field: usize) -> Option<EditTarget> {
        self.columns.borrow().get(field)?;
        let state = self.mixed.borrow();
        Some(EditTarget {
            target: state.target(state.point_at(row, Some(field))?),
            insert: self.insert_index() == Some(row),
            view_epoch: state.view_epoch,
        })
    }

    pub(super) fn candidate_position(&self, target: EditTarget) -> Option<(usize, usize)> {
        let (row, field) = self.mixed.borrow().resolve(target.target)?;
        Some((row, field?))
    }

    /// Resolve the captured identity, then recheck the existing edit eligibility.
    pub(super) fn resolve_edit_target(&self, target: EditTarget) -> Result<(usize, usize), String> {
        let stale = || super::l10n::t("data_page.stale_edit_target").to_owned();
        let (row, field) = {
            let state = self.mixed.borrow();
            if !self.root.is_mapped() || state.view_epoch != target.view_epoch {
                return Err(stale());
            }
            state
                .resolve(target.target)
                .and_then(|(row, field)| Some((row, field?)))
                .ok_or_else(stale)?
        };
        if target.insert != (self.insert_index() == Some(row)) {
            return Err(stale());
        }
        self.edit_block_reason(row, field)
            .map_or(Ok((row, field)), Err)
    }

    pub(super) fn resolve_full_target(&self, target: EditTarget) -> Result<(usize, usize), String> {
        self.resolve_active_target(target, false)
    }

    pub(super) fn resolve_inline_target(
        &self,
        target: EditTarget,
    ) -> Result<(usize, usize), String> {
        self.resolve_active_target(target, true)
    }

    fn resolve_active_target(
        &self,
        target: EditTarget,
        inline: bool,
    ) -> Result<(usize, usize), String> {
        let stale = || super::l10n::t("data_page.stale_edit_target").to_owned();
        if !self.root.is_mapped() {
            return Err(stale());
        }
        let (row, field) = {
            let state = self.mixed.borrow();
            if state.scope.workspace != target.target.scope.workspace
                || state.scope.page != target.target.scope.page
            {
                return Err(stale());
            }
            let row = state
                .rows
                .binary_search(&target.target.point.row)
                .map_err(|_| stale())?;
            let field = target.target.point.field.ok_or_else(stale)?.0;
            (row, field)
        };
        if target.insert != (self.insert_index() == Some(row))
            || inline && (target.insert || !self.detail_mode() && !self.column_is_visible(field))
        {
            return Err(stale());
        }
        self.edit_block_reason(row, field)
            .map_or(Ok((row, field)), Err)
    }

    pub(super) fn selected_cell(&self) -> Option<(usize, usize, gtk::Label)> {
        let state = self.mixed.borrow();
        let point = state.selection.focus.filter(|_| state.count() == 1)?;
        let (row, field) = state.resolve(state.target(point))?;
        let label = state
            .bound
            .iter()
            .find(|(_, bound)| **bound == point)?
            .0
            .clone()
            .downcast()
            .ok()?;
        Some((row, field?, label))
    }

    pub(super) fn focus_selected_grid_cell(self: &Rc<Self>, edit: bool) {
        if let Some((row, field, label)) = self.selected_cell() {
            if edit {
                self.start_grid_editor(row, field, &label);
            } else {
                self.focus_grid_row(label.upcast_ref());
            }
            return;
        }
        let location = {
            let state = self.mixed.borrow();
            state
                .selection
                .focus
                .filter(|point| point.field.is_some() && state.count() == 1)
                .and_then(|point| state.resolve(state.target(point)))
        };
        if let Some((row, Some(field))) = location {
            let column = self.header_columns.borrow().get(field).cloned();
            self.grid.scroll_to(
                row as u32,
                column.as_ref(),
                gtk::ListScrollFlags::FOCUS,
                None,
            );
            if edit {
                let target = self.capture_edit_target(row, field);
                let page = Rc::downgrade(self);
                self.grid.add_tick_callback(move |_, _| {
                    if let Some(page) = page.upgrade()
                        && let Some((row, field, label)) = page.selected_cell()
                        && page.capture_edit_target(row, field) == target
                    {
                        page.start_grid_editor(row, field, &label);
                    }
                    glib::ControlFlow::Break
                });
            }
        }
    }

    fn advance_edit(
        self: &Rc<Self>,
        row: usize,
        field: usize,
        key: gdk::Key,
        backwards: bool,
    ) -> bool {
        let state = self.mixed.borrow();
        let tab = matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab);
        let Some(column) = state
            .fields
            .iter()
            .position(|candidate| candidate.0 == field)
        else {
            return true;
        };
        let width = state.fields.len();
        let count = state.rows.len() * width;
        let start = row * width + column;
        let next = if tab {
            let candidates: Box<dyn Iterator<Item = usize>> = if backwards {
                Box::new((0..start).rev())
            } else {
                Box::new(start + 1..count)
            };
            candidates
                .map(|index| (index / width, state.fields[index % width].0))
                .find(|&(row, col)| self.edit_block_reason(row, col).is_none())
        } else {
            Some(((row + 1).min(state.rows.len() - 1), field))
        };
        let point = next.and_then(|(row, field)| state.point_at(row, Some(field)));
        drop(state);
        if let (Some((row, field)), Some(point)) = (next, point) {
            self.mixed
                .borrow_mut()
                .choose(point, gdk::ModifierType::empty());
            self.publish_selection();
            let column = self.header_columns.borrow().get(field).cloned();
            if let Some((_, _, label)) = self.selected_cell() {
                self.grid.scroll_to(
                    row as u32,
                    column.as_ref(),
                    gtk::ListScrollFlags::NONE,
                    None,
                );
                self.focus_grid_row(label.upcast_ref());
            } else {
                self.grid.scroll_to(
                    row as u32,
                    column.as_ref(),
                    gtk::ListScrollFlags::FOCUS,
                    None,
                );
            }
            true
        } else {
            self.focus_selected_grid_cell(false);
            // The native chain starts from the grid, not the removed editor.
            if let Some(window) = self.grid.root().and_downcast::<gtk::Window>() {
                window.child_focus(if backwards {
                    gtk::DirectionType::TabBackward
                } else {
                    gtk::DirectionType::TabForward
                });
            }
            true
        }
    }

    fn advance_detail_edit(&self, row: usize, field: usize, backwards: bool) -> bool {
        let next = if backwards {
            (0..field)
                .rev()
                .find(|&column| self.edit_block_reason(row, column).is_none())
        } else {
            (field + 1..self.detail_store.n_items() as usize)
                .find(|&column| self.edit_block_reason(row, column).is_none())
        };
        if let Some(next) = next {
            self.detail_grid
                .scroll_to(next as u32, None, gtk::ListScrollFlags::FOCUS, None);
            return true;
        }
        false
    }

    pub(super) fn schedule_edit_viewport(self: &Rc<Self>) {
        if self.inline_target().is_some() {
            self.edit_viewport_pending.set(true);
            if self.detail_mode() {
                self.detail_grid.queue_draw();
            } else {
                self.grid.queue_draw();
            }
        }
    }

    fn reconcile_edit_viewport(&self) {
        let Some(target) = self.inline_target() else {
            return;
        };
        if self.detail_mode() {
            self.reconcile_detail_editor(target);
            return;
        }
        if !self.grid.is_mapped() {
            return;
        }
        let label = self
            .mixed
            .borrow()
            .bound
            .iter()
            .find(|(_, point)| **point == target.target.point)
            .and_then(|(label, _)| label.clone().downcast::<gtk::Label>().ok());
        if let Some(label) = label
            && let Some(bounds) = label.compute_bounds(&self.grid)
        {
            let x = f64::from(bounds.x() + bounds.width() / 2.0);
            let y = f64::from(bounds.y() + bounds.height() / 2.0);
            if self
                .grid_hit(x, y)
                .is_some_and(|(hit, _)| hit.point == target.target.point)
            {
                let focus = self.edit_parked_focus.replace(false);
                self.mount_inline(&label, target, focus);
                return;
            }
        }
        self.park_inline_focus();
        self.unmount_inline(None);
        // GTK keeps its most recently focused row realized. Move that native cursor
        // to a row already under the viewport without moving the active logical target.
        if let Some((hit, _)) = self.grid_hit(
            f64::from(self.grid.width()) * 0.5,
            f64::from(self.grid.height()) * 0.5,
        ) && hit.point.row != target.target.point.row
            && let Some(row) = self.resolve_detail_row(hit.point.row)
        {
            self.change_selection_model(|| {
                self.grid
                    .scroll_to(row as u32, None, gtk::ListScrollFlags::FOCUS, None)
            });
        }
    }

    fn reconcile_detail_editor(&self, target: EditTarget) {
        if !self.detail_grid.is_mapped() {
            return;
        }
        if self.detail_row.get() == Some(target.target.point.row)
            && let Some(label) =
                Self::edit_target_field(target).and_then(|field| self.detail_value_label(field))
            && let Some(host) = label.parent()
            && let Some(bounds) = host.compute_bounds(&self.detail_grid)
            && self
                .detail_grid
                .pick(
                    f64::from(bounds.x() + bounds.width() / 2.0),
                    f64::from(bounds.y() + bounds.height() / 2.0),
                    gtk::PickFlags::DEFAULT,
                )
                .is_some_and(|widget| widget == host || widget.is_ancestor(&host))
        {
            let focus = self.edit_parked_focus.replace(false);
            self.mount_inline(&label, target, focus);
            return;
        }
        self.park_inline_focus();
        self.unmount_inline(None);
    }

    pub(super) fn edit_target_field(target: EditTarget) -> Option<usize> {
        target.target.point.field.map(|field| field.0)
    }

    pub(super) fn restore_grid_draft_id(&self, row: RowId) {
        self.mixed.borrow_mut().rows.push(row);
    }

    pub(super) fn selected_revert_cell(&self) -> Option<(usize, usize)> {
        let state = self.mixed.borrow();
        let point = state.selection.focus.filter(|_| state.count() == 1)?;
        let (row, column) = state.resolve(state.target(point))?;
        Some((row, column?))
    }

    pub(super) fn invalidate_grid_editor(&self) {
        self.mixed.borrow_mut().view_epoch += 1;
    }
}

fn selection_modifiers() -> gdk::ModifierType {
    gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
}

fn paint(
    widget: &gtk::Widget,
    point: Point,
    selection: &Selection,
    frame_updates: &Rc<RefCell<HashSet<gtk::Widget>>>,
) {
    let selected = point.field.is_some() && selection.contains(point);
    let focused = point.field.is_some() && selection.focus == Some(point);
    let selection_changed = selected != widget.has_css_class("sqarvo-cell-selected");
    let focus_changed = focused != widget.has_css_class("sqarvo-cell-selection-focus");
    if selection_changed {
        set_class(widget, "sqarvo-cell-selected", selected);
        if selected {
            widget.update_state(&[gtk::accessible::State::Selected(Some(true))]);
        } else {
            widget.reset_state(gtk::AccessibleState::Selected);
        }
    }
    if focus_changed {
        set_class(widget, "sqarvo-cell-selection-focus", focused);
    }
    if selection_changed || focus_changed {
        queue_cell_frame(widget, frame_updates);
    }
}

fn set_class(widget: &gtk::Widget, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

fn queue_cell_frame(label: &gtk::Widget, updates: &Rc<RefCell<HashSet<gtk::Widget>>>) {
    // Bind/unbind can run while GTK is constructing the cell. Update its CSS
    // after that pass, using the current child to handle a recycled frame.
    let mut pending = updates.borrow_mut();
    let schedule = pending.is_empty();
    pending.insert(label.clone());
    pending.extend(grid_cell_frame(label));
    if !schedule {
        return;
    }
    let updates = Rc::clone(updates);
    glib::idle_add_local_once(move || {
        let pending = updates.take();
        let frames: HashSet<_> = pending
            .into_iter()
            .filter_map(|widget| {
                if widget.css_name() == "cell" {
                    Some(widget)
                } else {
                    grid_cell_frame(&widget)
                }
            })
            .filter(|widget| widget.css_name() == "cell")
            .collect();
        for frame in frames {
            let label = frame.first_child().and_then(grid_cell_label);
            let has = |class| {
                label
                    .as_ref()
                    .is_some_and(|label| label.has_css_class(class))
            };
            let selected = has("sqarvo-cell-selected");
            set_class(&frame, "sqarvo-cell-selected", selected);
            set_class(
                &frame,
                "sqarvo-cell-selection-focus",
                has("sqarvo-cell-selection-focus"),
            );
            set_class(
                &frame,
                "sqarvo-cell-selection-dirty",
                selected && has("sqarvo-cell-dirty"),
            );
        }
    });
}

fn grid_cell_label(child: gtk::Widget) -> Option<gtk::Widget> {
    if let Some(overlay) = child.downcast_ref::<gtk::Overlay>() {
        overlay.child()
    } else {
        Some(child)
    }
}

fn grid_cell_frame(widget: &gtk::Widget) -> Option<gtk::Widget> {
    let parent = widget.parent()?;
    if parent.is::<gtk::Overlay>() {
        parent.parent()
    } else {
        Some(parent)
    }
}

pub(crate) fn scroll_drag_edge(
    adjustment: &gtk::Adjustment,
    pointer: f64,
    first: f64,
    last: f64,
    seconds: f64,
) {
    let edge = (adjustment.step_increment() / 2.0).clamp(8.0, 32.0);
    let delta = if pointer < first + edge {
        pointer - (first + edge)
    } else if pointer > last - edge {
        pointer - (last - edge)
    } else {
        return;
    };
    let speed = (delta / edge).clamp(-4.0, 4.0) * adjustment.step_increment() * 15.0;
    let value = adjustment.value() + speed * seconds;
    adjustment.set_value(value.clamp(
        adjustment.lower(),
        (adjustment.upper() - adjustment.page_size()).max(adjustment.lower()),
    ));
}
