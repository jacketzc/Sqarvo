//! Query clipboard requests use the shared bounded TSV codec and capture the
//! selected result before asking the system clipboard for data.

use super::ResultsView;
use crate::data_page::clipboard::{
    READ_TIMEOUT, TEXT_MIME, check_copy_value, clipboard_value, preview_value, read_clipboard, tsv,
};
use crate::data_page::selection::{CellRange, GridCommandStamp, SelectionMode};
use crate::export::{SqlTable, multi_row_insert};
use crate::l10n;
use crate::layout::{Gap, gap, metrics};
use crate::result_edit::ValidatedCells;
use gtk::{gdk, gio, glib, prelude::*};
use std::ops::Range;
use std::rc::Rc;

struct PasteTarget {
    stamp: GridCommandStamp,
    revision: u64,
    rows: Range<usize>,
    columns: Vec<usize>,
    exact: bool,
}

impl PasteTarget {
    fn check(&self, view: &ResultsView) -> Result<Rc<crate::result_edit::ResultEdit>, String> {
        view.edit()
            .filter(|edit| {
                view.grid.is_mapped()
                    && !view.edits_suspended()
                    && view.interaction.mixed.borrow().command_stamp() == self.stamp
                    && edit.revision() == self.revision
            })
            .ok_or_else(|| message("data_page.clipboard_stale"))
    }

    fn validate(
        &self,
        view: &ResultsView,
        matrix: &[Vec<tsv::Field>],
    ) -> Result<ValidatedCells, String> {
        let edit = self.check(view)?;
        let width = matrix[0].len();
        if self.exact && (matrix.len() != self.rows.len() || width != self.columns.len()) {
            return Err(message("data_page.clipboard_dimensions"));
        }
        if matrix.len() > self.rows.len() || width > self.columns.len() {
            return Err(message("data_page.clipboard_bounds"));
        }
        let store = view.row_store();
        let positions = self
            .rows
            .clone()
            .take(matrix.len())
            .map(|index| {
                store
                    .raw_index(index)
                    .ok_or_else(|| message("data_page.clipboard_loaded_rows"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        edit.validate_cells(matrix.iter().zip(positions).flat_map(|(fields, row)| {
            fields
                .iter()
                .zip(&self.columns)
                .map(move |(field, &column)| (row, column, field.value()))
        }))
    }
}

impl ResultsView {
    fn copy_targets(&self, insert: bool) -> Result<(Vec<usize>, Vec<usize>), String> {
        let mixed = self.interaction.mixed.borrow();
        let (mode, count) = mixed.summary();
        let (rows, columns) = match mode {
            SelectionMode::Rows => (
                mixed
                    .selected_rows()
                    .take(tsv::MAX_ROWS + 1)
                    .collect::<Vec<_>>(),
                (0..self.column_views.borrow().len()).collect::<Vec<_>>(),
            ),
            SelectionMode::Cells if !insert => {
                // Ctrl+A remains a compact rectangle; reject giant transfers before enumerating it.
                if count > tsv::MAX_CELLS {
                    return Err(tsv::Error::Shape.message());
                }
                let range = mixed
                    .cell_range()
                    .ok_or_else(|| message("data_page.clipboard_rectangle"))?;
                tsv::check_shape(range.rows.len(), range.columns.len())
                    .map_err(tsv::Error::message)?;
                (range.rows.collect(), range.columns)
            }
            _ => return Err(message("data_page.clipboard_select_cells")),
        };
        tsv::check_shape(rows.len(), columns.len()).map_err(tsv::Error::message)?;
        let store = self.row_store();
        let rows = rows
            .into_iter()
            .map(|index| {
                store
                    .raw_index(index)
                    .ok_or_else(|| message("data_page.clipboard_loaded_rows"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if self
            .edit()
            .is_some_and(|edit| rows.iter().any(|row| edit.is_removed(*row)))
        {
            return Err(message("data_page.row_removed"));
        }
        Ok((rows, columns))
    }

    pub(super) fn copy_available(&self, insert: bool) -> bool {
        self.copy_targets(insert).is_ok() && (!insert || self.edit().is_some())
    }

    pub(super) fn copy_grid(&self, insert: bool) -> Result<(), String> {
        let (rows, columns) = self.copy_targets(insert)?;
        let mut text = String::new();
        let mut sql_rows = Vec::new();
        let mut sql_bytes = 0usize;
        for (r, &row) in rows.iter().enumerate() {
            let row = self
                .row_at(row)
                .ok_or_else(|| message("data_page.clipboard_stale"))?;
            let mut sql_values = Vec::new();
            for (c, &column) in columns.iter().enumerate() {
                let value = row
                    .values
                    .get(column)
                    .ok_or_else(|| message("data_page.clipboard_stale"))?;
                if insert {
                    sql_bytes += check_copy_value(value, true)?.max(2);
                    if sql_bytes > tsv::MAX_BYTES {
                        return Err(tsv::Error::Bytes.message());
                    }
                    sql_values.push(value.clone());
                } else {
                    let value = clipboard_value(value)?;
                    let separator = if c != 0 {
                        "\t"
                    } else if r != 0 {
                        "\n"
                    } else {
                        ""
                    };
                    tsv::append_field(&mut text, separator, value.as_deref())
                        .map_err(tsv::Error::message)?;
                }
            }
            if insert {
                sql_rows.push(sql_values);
            }
        }
        if insert {
            let edit = self
                .edit()
                .ok_or_else(|| message("tabs.query_row_ops_readonly"))?;
            let table = SqlTable {
                name: edit.object.name.clone(),
                dialect: self.dialect(),
                comment: None,
                prelude: None,
            };
            let names: Vec<_> = columns
                .iter()
                .map(|&index| edit.columns[index].name.clone())
                .collect();
            text = multi_row_insert(&table, &names, &sql_rows);
            if text.len() > tsv::MAX_BYTES {
                return Err(tsv::Error::Bytes.message());
            }
        }
        let provider =
            gdk::ContentProvider::for_bytes(TEXT_MIME, &glib::Bytes::from_owned(text.into_bytes()));
        self.grid
            .display()
            .clipboard()
            .set_content(Some(&provider))
            .map_err(|_| message("data_page.clipboard_write"))
    }

    pub(super) fn paste_available(&self) -> Result<CellRange, String> {
        if self.owns_local_editor() {
            return Err(message("data_page.clipboard_busy"));
        }
        if self.edits_suspended() || self.edit().is_none() {
            return Err(message("tabs.query_row_ops_readonly"));
        }
        let mixed = self.interaction.mixed.borrow();
        if mixed.summary().1 > tsv::MAX_CELLS {
            return Err(tsv::Error::Shape.message());
        }
        let range = mixed
            .cell_range()
            .ok_or_else(|| message("data_page.clipboard_rectangle"))?;
        tsv::check_shape(range.rows.len(), range.columns.len()).map_err(tsv::Error::message)?;
        Ok(range)
    }

    pub(super) fn start_paste(self: &Rc<Self>) -> Result<(), String> {
        let CellRange {
            mut rows,
            mut columns,
        } = self.paste_available()?;
        let mixed = self.interaction.mixed.borrow();
        let stamp = mixed.command_stamp();
        let exact = rows.len() != 1 || columns.len() != 1;
        if !exact {
            columns = mixed
                .visible_fields()
                .into_iter()
                .skip_while(|&col| col != columns[0])
                .take(tsv::MAX_COLUMNS)
                .collect();
            rows.end = (rows.start + tsv::MAX_ROWS).min(self.selection.n_items() as usize);
        }
        drop(mixed);
        let target = PasteTarget {
            stamp,
            revision: self
                .edit()
                .ok_or_else(|| message("data_page.clipboard_stale"))?
                .revision(),
            rows,
            columns,
            exact,
        };
        let clipboard = self.grid.display().clipboard();
        let weak = Rc::downgrade(self);
        let read = glib::spawn_future_local(async move {
            let result =
                match glib::future_with_timeout(READ_TIMEOUT, read_clipboard(&clipboard)).await {
                    Ok(Ok(bytes)) => gio::spawn_blocking(move || tsv::parse(&bytes))
                        .await
                        .map_err(|_| message("data_page.clipboard_read"))
                        .and_then(|matrix| matrix.map_err(tsv::Error::message)),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(message("data_page.clipboard_timeout")),
                };
            if let Some(view) = weak.upgrade() {
                view.interaction.paste_read.take();
                view.report_grid_result(
                    result.and_then(|matrix| view.finish_paste(target, matrix)),
                );
                view.notify_state_changed();
            }
        });
        self.interaction.paste_read.replace(Some(read));
        self.notify_state_changed();
        Ok(())
    }

    pub(super) fn abort_paste(&self) {
        if let Some(read) = self.interaction.paste_read.take() {
            read.abort();
        }
        if let Some(dialog) = self.interaction.paste_preview.upgrade() {
            self.interaction.paste_preview.set(None);
            dialog.close();
        }
    }

    fn finish_paste(
        self: &Rc<Self>,
        target: PasteTarget,
        matrix: Vec<Vec<tsv::Field>>,
    ) -> Result<(), String> {
        let receipt = target.validate(self, &matrix)?;
        let has_null = matrix.iter().flatten().any(|field| field.value().is_none());
        if !has_null && matrix.len() == 1 && matrix[0].len() == 1 {
            let rows = target.check(self)?.stage_cells(receipt)?;
            self.after_batch(&rows);
            return Ok(());
        }
        self.paste_preview(target, receipt, matrix.len(), matrix[0].len(), has_null)
    }

    fn paste_preview(
        self: &Rc<Self>,
        target: PasteTarget,
        receipt: ValidatedCells,
        rows: usize,
        columns: usize,
        has_null: bool,
    ) -> Result<(), String> {
        let window = self
            .root
            .root()
            .and_downcast::<gtk::Window>()
            .ok_or_else(|| message("data_page.clipboard_stale"))?;
        let dialog = gtk::Window::builder()
            .title(l10n::t("data_page.paste_preview"))
            .transient_for(&window)
            .destroy_with_parent(true)
            .accessible_role(gtk::AccessibleRole::Dialog)
            .build();
        dialog.set_application(window.application().as_ref());
        let content = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        content.add_css_class("table-tool-panel");
        let changed = receipt
            .preview()
            .filter(|(_, _, before, after)| !crate::table_data::same_value(before, after))
            .count();
        let summary = l10n::tf(
            "data_page.paste_summary",
            &[
                ("first", (target.rows.start + 1).to_string()),
                ("last", (target.rows.start + rows).to_string()),
                ("rows", rows.to_string()),
                ("columns", columns.to_string()),
                ("changes", changed.to_string()),
            ],
        );
        content.append(&preview_label(&summary));
        if has_null {
            content.append(&preview_label(l10n::t("data_page.paste_null_warning")));
        }
        let fields = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        for (row, column, before, after) in receipt.preview().take(12) {
            let name = self.column_views.borrow()[column].name.clone();
            fields.append(&preview_label(&format!(
                "{} · {}   {} → {}",
                row + 1,
                name,
                preview_value(before),
                preview_value(after)
            )));
        }
        let scroll = gtk::ScrolledWindow::builder()
            .max_content_height(metrics().query_menu_max_height)
            .propagate_natural_height(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&fields)
            .build();
        content.append(&scroll);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        footer.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label(l10n::t("data_page.paste_cancel"));
        let stage = gtk::Button::with_label(l10n::t("data_page.paste_stage"));
        footer.append(&cancel);
        footer.append(&stage);
        content.append(&footer);
        dialog.set_default_widget(Some(&cancel));
        dialog.set_child(Some(&content));
        let weak = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        });
        let weak = Rc::downgrade(self);
        dialog.connect_close_request(move |_| {
            if let Some(view) = weak.upgrade() {
                view.interaction.paste_preview.set(None);
                view.notify_state_changed();
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        let window = dialog.downgrade();
        let receipt = std::cell::RefCell::new(Some(receipt));
        stage.connect_clicked(move |_| {
            if let (Some(view), Some(dialog), Some(receipt)) =
                (weak.upgrade(), window.upgrade(), receipt.take())
            {
                let result = target
                    .check(&view)
                    .and_then(|edit| edit.stage_cells(receipt));
                dialog.close();
                match result {
                    Ok(rows) => view.after_batch(&rows),
                    Err(error) => view.set_detail(&error),
                }
            }
        });
        self.interaction.paste_preview.set(Some(&dialog));
        dialog.present();
        Ok(())
    }
}

fn preview_label(value: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(value));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

fn message(key: &'static str) -> String {
    l10n::t(key).to_owned()
}
