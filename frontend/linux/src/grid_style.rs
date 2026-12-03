//! Native table presentation shared by browsing, row details, and SQL results.

use gtk::pango;
use gtk::prelude::*;

use crate::backend::query::{CellStyle, CellView};
use crate::l10n;
use crate::layout::{Metrics, Tier};

/// Measures the same displayed text, fonts and padding in both native grids.
pub(crate) struct ColumnMeasure {
    context: pango::Context,
    metrics: Metrics,
    cell: pango::Layout,
    cell_font: pango::FontDescription,
}

impl ColumnMeasure {
    pub(crate) fn new(grid: &gtk::ColumnView, metrics: Metrics) -> Self {
        let context = grid.pango_context();
        let cell_font = grid_font(metrics.table_grid_font, pango::Weight::Medium);
        let cell = text_layout(&context, &cell_font);
        Self {
            context,
            metrics,
            cell,
            cell_font,
        }
    }

    pub(crate) fn header(&self, title: &str) -> i32 {
        let font = grid_font(self.metrics.table_grid_font, pango::Weight::Semibold);
        measure_text(&text_layout(&self.context, &font), title)
    }

    pub(crate) fn plain(&self, text: &str) -> i32 {
        self.cell.set_font_description(Some(&self.cell_font));
        measure_text(&self.cell, text)
    }

    pub(crate) fn cell(&self, cell: &CellView) -> i32 {
        let mut font = self.cell_font.clone();
        match cell.style {
            CellStyle::Binary | CellStyle::Number | CellStyle::Temporal | CellStyle::Structured => {
                font.set_family("monospace");
            }
            CellStyle::Null => font.set_style(pango::Style::Italic),
            CellStyle::Boolean => font.set_weight(pango::Weight::Semibold),
            CellStyle::Normal | CellStyle::Empty | CellStyle::Unsupported => {}
        }
        self.cell.set_font_description(Some(&font));
        measure_text(&self.cell, cell_text(cell))
    }

    pub(crate) fn limit(&self) -> i32 {
        self.metrics.table_grid_column_max - column_padding(&self.metrics)
    }

    pub(crate) fn fit(&self, widest: i32) -> i32 {
        fitted_width(&self.metrics, widest)
    }
}

pub(crate) fn row_number_width<T: AsRef<str>>(
    grid: &gtk::ColumnView,
    metrics: &Metrics,
    labels: impl IntoIterator<Item = T>,
) -> i32 {
    let mut font = grid_font(metrics.font_status, pango::Weight::Bold);
    font.set_family("monospace");
    let layout = text_layout(&grid.pango_context(), &font);
    labels
        .into_iter()
        .map(|label| measure_text(&layout, label.as_ref()) + column_padding(metrics))
        .fold(metrics.table_grid_row_number_width, i32::max)
}

pub(crate) fn manual_width_for_tier((width, from): (i32, Tier), to: Tier) -> i32 {
    if from == to {
        width
    } else {
        crate::window_state::rescale(width, from, to).max(1)
    }
}

pub(crate) fn resize_sentinel() -> gtk::ColumnViewColumn {
    // GTK skips the final model column when handling header resize gestures.
    let sentinel = gtk::ColumnViewColumn::new(None, None::<gtk::ListItemFactory>);
    sentinel.set_visible(false);
    sentinel
}

fn fitted_width(metrics: &Metrics, widest: i32) -> i32 {
    (widest + column_padding(metrics))
        .clamp(metrics.table_grid_column_min, metrics.table_grid_column_max)
}

fn column_padding(metrics: &Metrics) -> i32 {
    2 * metrics.table_grid_cell_padding + metrics.table_grid_line
}

fn grid_font(pixel_size: i32, weight: pango::Weight) -> pango::FontDescription {
    let base = gtk::Settings::default()
        .and_then(|settings| settings.gtk_font_name())
        .map_or_else(|| "Sans 11".to_owned(), |name| name.to_string());
    let mut font = pango::FontDescription::from_string(&base);
    font.set_absolute_size(f64::from(pixel_size) * f64::from(pango::SCALE));
    font.set_weight(weight);
    font
}

fn text_layout(context: &pango::Context, font: &pango::FontDescription) -> pango::Layout {
    let layout = pango::Layout::new(context);
    layout.set_font_description(Some(font));
    layout.set_single_paragraph_mode(true);
    layout
}

fn measure_text(layout: &pango::Layout, text: &str) -> i32 {
    layout.set_text(text);
    layout.pixel_size().0
}

pub(crate) fn view(selection: impl IsA<gtk::SelectionModel>) -> gtk::ColumnView {
    let grid = gtk::ColumnView::new(Some(selection));
    grid.set_show_row_separators(true);
    grid.set_show_column_separators(true);
    grid.set_reorderable(false);
    grid.add_css_class("sqarvo-grid");
    grid.add_css_class("sqarvo-data-grid");
    grid
}

pub(crate) fn viewport(grid: &gtk::ColumnView) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .overlay_scrolling(false)
        .vexpand(true)
        .child(grid)
        .build()
}

pub(crate) fn frame(scroll: &gtk::ScrolledWindow) -> gtk::Overlay {
    let frame = gtk::Overlay::builder().child(scroll).build();
    frame.add_css_class("sqarvo-data-grid-frame");
    frame
}

pub(crate) fn cell_text(cell: &CellView) -> &str {
    if cell.style == CellStyle::Empty {
        "\"\""
    } else {
        &cell.text
    }
}

pub(crate) fn value_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_single_line_mode(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.add_css_class("sqarvo-cell");
    label
}

pub(crate) fn number_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(1.0);
    label.set_single_line_mode(true);
    label.add_css_class("sqarvo-row-number");
    label
}

pub(crate) fn bind_value(label: &gtk::Label, cell: &CellView, dirty: bool, deleted: bool) {
    label.set_text(cell_text(cell));
    if !matches!(cell.style, CellStyle::Normal) {
        label.add_css_class(cell.style.css_class());
    }
    if cell.style.is_numeric() {
        label.set_xalign(1.0);
    }
    if deleted {
        label.add_css_class("sqarvo-row-deleted");
    } else if dirty {
        label.add_css_class("sqarvo-cell-dirty");
    }
    let mut tooltip = cell.tooltip.clone();
    if cell.truncated {
        tooltip.push('\n');
        tooltip.push_str(l10n::t("data_page.cell_truncated_tip"));
    }
    if dirty {
        tooltip.push('\n');
        tooltip.push_str(l10n::t("data_page.cell_dirty_tip"));
    }
    if !tooltip.is_empty() {
        label.set_tooltip_text(Some(&tooltip));
        label.update_property(&[gtk::accessible::Property::Description(&tooltip)]);
    }
}

pub(crate) fn reset_value(label: &gtk::Label) {
    for class in [
        "sqarvo-cell-null",
        "sqarvo-cell-empty",
        "sqarvo-cell-mono",
        "sqarvo-cell-number",
        "sqarvo-cell-bool",
        "sqarvo-cell-temporal",
        "sqarvo-cell-structured",
        "sqarvo-cell-unsupported",
        "sqarvo-cell-dirty",
        "sqarvo-row-deleted",
    ] {
        label.remove_css_class(class);
    }
    label.set_xalign(0.0);
    label.set_text("");
    label.set_tooltip_text(None);
    label.reset_property(gtk::AccessibleProperty::Description);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_fit_adds_grid_padding_and_uses_each_tiers_bounds() {
        for (tier, lower, upper) in [
            (Tier::Compact, 64, 200),
            (Tier::Comfortable, 80, 250),
            (Tier::Large, 96, 300),
        ] {
            let metrics = Metrics::for_tier(tier);
            let padding = 2 * metrics.table_grid_cell_padding + metrics.table_grid_line;
            assert_eq!(fitted_width(&metrics, 0), lower);
            assert_eq!(fitted_width(&metrics, lower), lower + padding);
            assert_eq!(fitted_width(&metrics, upper - padding - 1), upper - 1);
            assert_eq!(fitted_width(&metrics, upper + 100), upper);
        }
    }

    #[test]
    fn user_width_round_trip_uses_original_tier_without_automatic_clamp() {
        let saved = (273, Tier::Compact);
        assert_eq!(manual_width_for_tier(saved, Tier::Comfortable), 341);
        assert_eq!(manual_width_for_tier(saved, Tier::Large), 410);
        assert_eq!(manual_width_for_tier(saved, Tier::Compact), 273);
    }
}
