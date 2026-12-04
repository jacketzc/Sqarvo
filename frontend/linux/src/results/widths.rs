use super::{ResultsView, RowStore};
use crate::grid_style::{self, ColumnMeasure};
use crate::layout::{Tier, current_tier, metrics};
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;

// Yield to GTK between chunks, even when the entire loaded result must be fitted.
const CELLS_PER_IDLE: usize = 128;

#[derive(Default)]
pub(super) struct ResultWidths {
    tier: Option<Tier>,
    columns: Vec<ColumnWidth>,
}

#[derive(Default)]
struct ColumnWidth {
    manual: Option<(i32, Tier)>,
    automatic: Option<WidthScan>,
    published: Option<i32>,
}

struct WidthScan {
    next_row: usize,
    widest: i32,
}

impl WidthScan {
    fn new(widest: i32) -> Self {
        Self {
            next_row: 0,
            widest,
        }
    }

    fn advance(
        &mut self,
        store: &RowStore,
        index: usize,
        target: usize,
        measure: &ColumnMeasure,
    ) -> bool {
        let rows = store.imp().rows.borrow();
        let end = target.min(rows.len());
        let chunk_end = end.min(self.next_row + CELLS_PER_IDLE);
        while self.next_row < chunk_end && self.widest < measure.limit() {
            if let Some(cell) = rows[self.next_row].cells.get(index) {
                self.widest = self.widest.max(measure.cell(cell));
            }
            self.next_row += 1;
        }
        if self.widest >= measure.limit() {
            self.next_row = end;
        }
        self.next_row >= end
    }
}

impl ResultsView {
    pub(super) fn invalidate_width_pass(&self) {
        self.width_generation
            .set(self.width_generation.get().wrapping_add(1));
        self.width_pass.set(false);
    }

    pub(super) fn restore_column_widths(self: &Rc<Self>, event: &str) {
        let tier = current_tier();
        let min = metrics().table_grid_column_min;
        let store = self.store.borrow().clone();
        let mut widths = store.imp().widths.borrow_mut();
        widths
            .columns
            .resize_with(self.column_views.borrow().len(), ColumnWidth::default);
        if widths.tier != Some(tier) {
            for column in &mut widths.columns {
                column.automatic = None;
                column.published = None;
            }
            widths.tier = Some(tier);
        }
        for (index, width) in widths.columns.iter().enumerate() {
            let manual = width
                .manual
                .map(|saved| grid_style::manual_width_for_tier(saved, tier));
            self.set_result_column_width(index, manual.or(width.published).unwrap_or(min));
            if let Some(manual) = manual {
                self.log_width(index, event, manual);
            }
        }
        drop(widths);
        self.size_row_number();
        self.schedule_auto_widths();
    }

    pub(crate) fn reapply_column_widths(self: &Rc<Self>) {
        if !self.columns.borrow().is_empty() {
            self.settle_scroll_layout();
            self.invalidate_width_pass();
            self.restore_column_widths(&format!("density-{}", current_tier().id()));
        }
    }

    pub(super) fn size_row_number(&self) {
        if let Some(column) = self.columns.borrow().first() {
            let store = self.store.borrow();
            let last = store
                .row_at(store.rows_len().saturating_sub(1))
                .map_or(0, |row| row.number);
            let labels = [
                last.to_string(),
                format!("●{last}"),
                format!("×{last}"),
                format!("!{last}"),
            ];
            let width = grid_style::row_number_width(&self.grid, &metrics(), labels);
            if column.fixed_width() != width {
                column.set_fixed_width(width);
            }
        }
    }

    pub(super) fn schedule_auto_widths(self: &Rc<Self>) {
        if self.column_views.borrow().is_empty() || self.width_pass.replace(true) {
            return;
        }
        let generation = self.width_generation.get();
        let weak = Rc::downgrade(self);
        let measure = ColumnMeasure::new(&self.grid, metrics());
        let mut index = 0;
        let mut target = None;
        glib::idle_add_local(move || {
            let Some(view) = weak
                .upgrade()
                .filter(|view| view.width_generation.get() == generation)
            else {
                return glib::ControlFlow::Break;
            };
            let store = view.store.borrow().clone();
            let end = *target.get_or_insert_with(|| store.rows_len());
            if view.advance_auto_width(&store, index, end, &measure) {
                index += 1;
            }
            if index == view.column_views.borrow().len() {
                if end == store.rows_len() {
                    view.width_pass.set(false);
                    return glib::ControlFlow::Break;
                }
                index = 0;
                target = None;
            }
            glib::ControlFlow::Continue
        });
    }

    fn advance_auto_width(
        &self,
        store: &RowStore,
        index: usize,
        end: usize,
        measure: &ColumnMeasure,
    ) -> bool {
        let mut widths = store.imp().widths.borrow_mut();
        let state = &mut widths.columns[index];
        if state.manual.is_some() {
            return true;
        }
        let scan = state.automatic.get_or_insert_with(|| {
            let title = self.columns.borrow()[index + 1].title().unwrap_or_default();
            WidthScan::new(measure.header(&title))
        });
        if !scan.advance(store, index, end, measure) {
            return false;
        }
        let width = measure.fit(scan.widest);
        if state.published.replace(width) != Some(width) {
            drop(widths);
            self.set_result_column_width(index, width);
            self.log_width(index, "auto", width);
        }
        true
    }

    pub(super) fn watch_column_width(
        self: &Rc<Self>,
        index: usize,
        column: &gtk::ColumnViewColumn,
    ) {
        let weak = Rc::downgrade(self);
        let serial = Rc::new(Cell::new(0_u64));
        column.connect_fixed_width_notify(move |column| {
            let Some(view) = weak.upgrade().filter(|view| {
                !view.setting_width.get() && view.columns.borrow().get(index + 1) == Some(column)
            }) else {
                return;
            };
            serial.set(serial.get().wrapping_add(1));
            let width = column.fixed_width();
            if width >= 0 {
                view.record_manual_width(index, width, "manual");
            } else {
                // Native double-click resets fixed-width to -1. Keep the last width until the fit
                // over the loaded rows finishes. A new drag, result or density invalidates it.
                view.fit_loaded_rows(index, column, Rc::clone(&serial));
            }
        });
    }

    fn fit_loaded_rows(
        self: &Rc<Self>,
        index: usize,
        column: &gtk::ColumnViewColumn,
        serial: Rc<Cell<u64>>,
    ) {
        let tier = current_tier();
        let m = metrics();
        let store = self.store.borrow().clone();
        let state = &mut store.imp().widths.borrow_mut().columns[index];
        let prior = state
            .manual
            .map(|saved| grid_style::manual_width_for_tier(saved, tier))
            .or(state.published)
            .unwrap_or(m.table_grid_column_min);
        state.manual.get_or_insert((prior, tier));
        let target = store.rows_len();
        let measure = ColumnMeasure::new(&self.grid, m);
        let mut scan = WidthScan::new(measure.header(&column.title().unwrap_or_default()));
        let generation = self.width_generation.get();
        let request = serial.get();
        let weak = Rc::downgrade(self);
        glib::idle_add_local(move || {
            let Some(view) = weak.upgrade().filter(|view| {
                view.width_generation.get() == generation && serial.get() == request
            }) else {
                return glib::ControlFlow::Break;
            };
            // Leave the notify emission before restoring the native property.
            if view.columns.borrow()[index + 1].fixed_width() == -1 {
                view.set_result_column_width(index, prior);
            }
            if !scan.advance(&view.store.borrow(), index, target, &measure) {
                return glib::ControlFlow::Continue;
            }
            let width = measure.fit(scan.widest);
            view.set_result_column_width(index, width);
            view.record_manual_width(index, width, "fit");
            glib::ControlFlow::Break
        });
    }

    fn record_manual_width(&self, index: usize, width: i32, event: &str) {
        self.store.borrow().imp().widths.borrow_mut().columns[index].manual =
            Some((width, current_tier()));
        self.log_width(index, event, width);
    }

    fn set_result_column_width(&self, index: usize, width: i32) {
        let column = self.columns.borrow()[index + 1].clone();
        if column.fixed_width() != width {
            self.setting_width.set(true);
            column.set_fixed_width(width);
            self.setting_width.set(false);
        }
    }

    fn log_width(&self, index: usize, event: &str, width: i32) {
        if !self.preview_read_only && crate::qa::enabled() {
            eprintln!(
                "[query.width] {event} {}={width}",
                self.column_views.borrow()[index].name
            );
        }
    }
}
