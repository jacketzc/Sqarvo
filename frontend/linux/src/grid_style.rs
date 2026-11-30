//! Native table presentation shared by browsing, row details, and SQL results.

use gtk::prelude::*;

use crate::backend::query::{CellStyle, CellView};
use crate::l10n;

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
