//! Clipboard transfers and native context commands for the table grid.

pub(crate) mod tsv;

use super::history::{CandidateTarget, CellCandidate, ValidatedCells};
use super::selection::{CellRange, GridCommandStamp, SelectionMode};
use super::{Condition, DataPage, DataState, ObjectRef, Operator, TopTool, edit_text, l10n};
use crate::context_menu::{ContextMenu, Entry};
use crate::proto::common::v1::{ColumnValue, ValueKind, column_value::Value};
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use tsv::{MAX_BYTES, MAX_CELLS, MAX_COLUMNS, MAX_FIELD, MAX_ROWS};

pub(crate) const TEXT_MIME: &str = "text/plain;charset=utf-8";
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct ClipboardState {
    read: RefCell<Option<glib::JoinHandle<()>>>,
    parsing: Cell<bool>,
    preview: glib::WeakRef<gtk::Window>,
}

impl Drop for ClipboardState {
    fn drop(&mut self) {
        if let Some(read) = self.read.get_mut().take() {
            read.abort();
        }
        if let Some(preview) = self.preview.upgrade() {
            preview.close();
        }
    }
}

pub(super) struct GridContext {
    stamp: GridCommandStamp,
    table: ObjectRef,
    draft: u64,
}

impl GridContext {
    pub(super) fn capture(page: &DataPage) -> Option<Self> {
        Some(Self {
            stamp: page.grid_command_stamp(),
            table: page.table_reference()?,
            draft: page.history.revision.get(),
        })
    }

    pub(super) fn check(&self, page: &DataPage) -> Result<(), String> {
        if !page.grid.is_mapped()
            || page.state.get() == DataState::Disconnected
            || page.grid_command_stamp() != self.stamp
            || page.history.revision.get() != self.draft
            || page.table.borrow().as_ref().map(|table| &table.reference) != Some(&self.table)
        {
            return Err(message("data_page.clipboard_stale"));
        }
        Ok(())
    }
}

/// Candidate positions and identities captured before starting GDK I/O.
struct PasteTarget {
    context: GridContext,
    first_row: usize,
    columns: Vec<usize>,
    targets: Vec<Vec<CandidateTarget>>,
    exact: bool,
}

impl PasteTarget {
    fn capture(page: &DataPage, selection: CellRange) -> Result<Self, String> {
        let context =
            GridContext::capture(page).ok_or_else(|| message("data_page.clipboard_stale"))?;
        let first_row = selection.rows.start;
        let exact = selection.rows.len() != 1 || selection.columns.len() != 1;
        let (rows, columns) = if exact {
            (selection.rows, selection.columns)
        } else {
            let first_column = selection.columns[0];
            let columns = page
                .visible_column_indices()
                .into_iter()
                .skip_while(|&column| column != first_column)
                .take(MAX_COLUMNS)
                .collect();
            let loaded = page
                .draft
                .borrow()
                .as_ref()
                .map_or(0, |draft| draft.rows().len());
            (first_row..loaded.min(first_row + MAX_ROWS), columns)
        };
        let targets = rows
            .enumerate()
            .map(|(offset, row)| {
                // The furthest possible field in this row belongs to a matrix
                // with at least offset + 1 rows. Larger shapes cannot be pasted.
                columns
                    .iter()
                    .take(MAX_CELLS / (offset + 1))
                    .map(|&column| {
                        page.capture_candidate_target(row, column)
                            .ok_or_else(|| message("data_page.clipboard_stale"))
                    })
                    .collect()
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            context,
            first_row,
            columns,
            targets,
            exact,
        })
    }

    fn validate(
        &self,
        page: &DataPage,
        matrix: &[Vec<tsv::Field>],
    ) -> Result<ValidatedCells, String> {
        self.context.check(page)?;
        let width = matrix[0].len();
        if self.exact && (matrix.len() != self.targets.len() || width != self.columns.len()) {
            return Err(message("data_page.clipboard_dimensions"));
        }
        if matrix.len() > self.targets.len() || width > self.columns.len() {
            let error = message("data_page.clipboard_bounds");
            return Err(if matrix.len() > self.targets.len() {
                page.cell_candidate_error(
                    self.first_row + self.targets.len(),
                    self.columns[0],
                    error,
                )
            } else {
                l10n::tf(
                    "data_page.edit_candidate_error",
                    &[
                        ("row", page.grid_row_number(self.first_row).to_string()),
                        ("column", (self.columns.len() + 1).to_string()),
                        ("error", error),
                    ],
                )
            });
        }
        let draft = page.draft.borrow();
        let draft = draft
            .as_ref()
            .ok_or_else(|| message("data_page.clipboard_stale"))?;
        for (offset, fields) in matrix.iter().enumerate() {
            let row = self.first_row + offset;
            if draft.rows().get(row).is_none_or(|row| row.key.is_empty()) {
                return Err(page.cell_candidate_error(
                    row,
                    self.columns[0],
                    message("data_page.clipboard_loaded_rows"),
                ));
            }
            if fields.len() > self.targets[offset].len() {
                return Err(message("data_page.clipboard_shape"));
            }
        }
        page.validate_cell_candidates(matrix.iter().zip(&self.targets).flat_map(
            |(row, targets)| {
                row.iter()
                    .zip(targets)
                    .map(|(field, &target)| CellCandidate {
                        target,
                        text: field.value(),
                    })
            },
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Copy,
    Paste,
    Edit,
    OpenEditor,
    SetNull,
    Filter,
    RevertCell,
    CopyRows,
    CopyInsert,
    Details,
    RevertRows,
    Delete,
}

impl Command {
    fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Copy => "data_page.menu_copy_cell",
            Self::Paste => "data_page.menu_paste_cell",
            Self::Edit => "data_page.menu_edit_cell",
            Self::OpenEditor => "data_page.menu_open_editor",
            Self::SetNull => "data_page.menu_set_null",
            Self::Filter => "data_page.menu_filter_value",
            Self::RevertCell => "data_page.menu_revert_cell",
            Self::CopyRows => "data_page.menu_copy_rows",
            Self::CopyInsert => "data_page.menu_copy_insert",
            Self::Details => "data_page.menu_row_details",
            Self::RevertRows => "data_page.menu_revert_rows",
            Self::Delete => "data_page.menu_delete_row",
        })
    }

    fn requires_write_access(self) -> bool {
        matches!(
            self,
            Self::Paste
                | Self::Edit
                | Self::OpenEditor
                | Self::SetNull
                | Self::RevertCell
                | Self::RevertRows
                | Self::Delete
        )
    }
}

impl DataPage {
    pub(super) fn grid_row_number(&self, row: usize) -> u64 {
        self.pager.get().offset.saturating_add(row as u64 + 1)
    }

    pub(super) fn cell_candidate_error(&self, row: usize, column: usize, error: String) -> String {
        let name = self
            .columns
            .borrow()
            .get(column)
            .map_or_else(|| (column + 1).to_string(), |column| column.name.clone());
        l10n::tf(
            "data_page.edit_candidate_error",
            &[
                ("row", self.grid_row_number(row).to_string()),
                ("column", name),
                ("error", error),
            ],
        )
    }

    fn clipboard_cell_range(&self) -> Result<CellRange, String> {
        let (mode, count) = self.selection_summary();
        if mode != SelectionMode::Cells {
            return Err(message("data_page.clipboard_select_cells"));
        }
        if count > MAX_CELLS {
            return Err(tsv::Error::Shape.message());
        }
        let range = self
            .selected_cell_range()
            .ok_or_else(|| message("data_page.clipboard_rectangle"))?;
        tsv::check_shape(range.rows.len(), range.columns.len()).map_err(tsv::Error::message)?;
        Ok(range)
    }

    fn read_value<'a>(
        &self,
        draft: &'a crate::table_data::TableDraft,
        row: usize,
        column: usize,
    ) -> Result<&'a ColumnValue, String> {
        if self.store.row(row).is_some_and(|row| row.borrow().missing) {
            return Err(self.cell_candidate_error(row, column, message("data_page.row_removed")));
        }
        draft
            .rows()
            .get(row)
            .filter(|row| !row.removed)
            .and_then(|row| row.current.get(column))
            .ok_or_else(|| {
                self.cell_candidate_error(row, column, message("data_page.clipboard_loaded_rows"))
            })
    }

    fn copy_selection(&self, command: Command) -> Result<(Vec<usize>, Vec<usize>), String> {
        if command == Command::Copy {
            let range = self.clipboard_cell_range()?;
            Ok((range.rows.collect(), range.columns))
        } else {
            let rows = self.selected_rows();
            if rows.is_empty() {
                return Err(message("data_page.copy_no_selection"));
            }
            let field_count = self.columns.borrow().len();
            tsv::check_shape(rows.len(), field_count).map_err(tsv::Error::message)?;
            Ok((rows, (0..field_count).collect()))
        }
    }

    fn copy_text(&self, command: Command) -> Result<(String, usize), String> {
        let (rows, columns) = self.copy_selection(command)?;
        let draft = self.draft.borrow();
        let draft = draft
            .as_ref()
            .ok_or_else(|| message("data_page.st_no_table"))?;
        let mut text = String::new();
        let mut sql_rows = Vec::new();
        let mut sql_bytes = 0usize;
        for (r, &row) in rows.iter().enumerate() {
            let mut sql_values = Vec::new();
            for (c, &column) in columns.iter().enumerate() {
                let value = self.read_value(draft, row, column)?;
                let location = |error| self.cell_candidate_error(row, column, error);
                if command == Command::CopyInsert {
                    sql_bytes += check_copy_value(value, true).map_err(location)?.max(2);
                    if sql_bytes > MAX_BYTES {
                        return Err(tsv::Error::Bytes.message());
                    }
                    sql_values.push(value.clone());
                } else {
                    let body = clipboard_value(value).map_err(location)?;
                    let separator = if c != 0 {
                        "\t"
                    } else if r != 0 {
                        "\n"
                    } else {
                        ""
                    };
                    tsv::append_field(&mut text, separator, body.as_deref())
                        .map_err(tsv::Error::message)?;
                }
            }
            if command == Command::CopyInsert {
                sql_rows.push(sql_values);
            }
        }
        if command == Command::CopyInsert {
            let table = self.sql_table()?;
            text = crate::export::multi_row_insert(&table, &self.export_columns(), &sql_rows);
            if text.len() > MAX_BYTES {
                return Err(tsv::Error::Bytes.message());
            }
        }
        Ok((text, rows.len()))
    }

    fn copy_grid(&self, command: Command) -> Result<(), String> {
        let (text, rows) = self.copy_text(command)?;
        let bytes = text.len();
        let display = self.grid.display();
        let provider =
            gdk::ContentProvider::for_bytes(TEXT_MIME, &glib::Bytes::from_owned(text.into_bytes()));
        display
            .clipboard()
            .set_content(Some(&provider))
            .map_err(|_| message("data_page.clipboard_write"))?;
        if crate::qa::enabled() {
            eprintln!("[qa.clipboard] copy {rows} rows {bytes} bytes");
        }
        if command == Command::CopyInsert {
            self.note_action(&l10n::tf_n(
                "data_page.copy_copied",
                rows as i64,
                &[("rows", rows.to_string())],
            ));
        }
        Ok(())
    }

    fn paste_available(&self) -> Result<CellRange, String> {
        if self.clipboard.read.borrow().is_some() || self.clipboard.preview.upgrade().is_some() {
            return Err(message("data_page.clipboard_busy"));
        }
        let range = self.clipboard_cell_range()?;
        let row = range.rows.start;
        let column = range.columns[0];
        if self.insert_index() == Some(row) {
            return Err(self.cell_candidate_error(
                row,
                column,
                message("data_page.clipboard_loaded_rows"),
            ));
        }
        if let Some(reason) = self.edit_block_reason(row, column) {
            return Err(self.cell_candidate_error(row, column, reason));
        }
        Ok(range)
    }

    pub(super) fn cancel_paste_read(&self) {
        if self.clipboard.parsing.get() {
            // The bounded parser is already in the worker pool. Keep its slot
            // occupied until it returns, then discard via the captured context.
            return;
        }
        let read = self.clipboard.read.borrow_mut().take();
        if let Some(read) = read {
            read.abort();
            self.set_status(l10n::t("data_page.clipboard_stale"), "warning");
        }
    }

    pub(super) fn retire_clipboard(&self) {
        if let Some(read) = self.clipboard.read.borrow_mut().take() {
            read.abort();
        }
        self.clipboard.parsing.set(false);
        if let Some(preview) = self.clipboard.preview.upgrade() {
            preview.close();
        }
        self.close_row_menu();
    }

    fn start_paste(self: &Rc<Self>) -> Result<(), String> {
        let target = PasteTarget::capture(self, self.paste_available()?)?;
        if crate::qa::enabled() {
            eprintln!("[qa.clipboard] read");
        }
        let clipboard = self.grid.display().clipboard();
        let weak = Rc::downgrade(self);
        let read = glib::spawn_future_local(async move {
            let result =
                match glib::future_with_timeout(READ_TIMEOUT, read_clipboard(&clipboard)).await {
                    Ok(Ok(bytes)) => {
                        let Some(page) = weak.upgrade() else { return };
                        page.clipboard.parsing.set(true);
                        drop(page);
                        gio::spawn_blocking(move || tsv::parse(&bytes))
                            .await
                            .map_err(|_| message("data_page.clipboard_read"))
                            .and_then(|matrix| matrix.map_err(tsv::Error::message))
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(message("data_page.clipboard_timeout")),
                };
            if let Some(page) = weak.upgrade() {
                page.clipboard.parsing.set(false);
                page.clipboard.read.borrow_mut().take();
                let result = target
                    .context
                    .check(&page)
                    .and(result)
                    .and_then(|matrix| page.finish_paste(target, &matrix));
                page.report_grid_result(result);
            }
        });
        self.clipboard.read.replace(Some(read));
        Ok(())
    }

    fn finish_paste(
        self: &Rc<Self>,
        target: PasteTarget,
        matrix: &[Vec<tsv::Field>],
    ) -> Result<(), String> {
        let null_marker = matrix.iter().flatten().any(|field| field.value().is_none());
        let receipt = target.validate(self, matrix)?;
        if !null_marker && matrix.len() == 1 && matrix[0].len() == 1 {
            self.apply_cell_candidates(receipt)?;
            self.restore_paste_focus(target.context.stamp);
            return Ok(());
        }
        self.show_paste_preview(target, matrix.len(), matrix[0].len(), null_marker, receipt)
    }

    fn restore_paste_focus(self: &Rc<Self>, stamp: GridCommandStamp) {
        let page = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(page) = page.upgrade()
                && page.grid.is_mapped()
                && !page.has_active_edit()
                && page.grid_command_stamp() == stamp
            {
                page.focus_grid_selection();
            }
        });
    }

    fn show_paste_preview(
        self: &Rc<Self>,
        target: PasteTarget,
        rows: usize,
        columns: usize,
        null_marker: bool,
        receipt: ValidatedCells,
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
        let cancel = gtk::Button::with_label(l10n::t("data_page.paste_cancel"));
        let stage = gtk::Button::with_label(l10n::t("data_page.paste_stage"));
        dialog.set_default_widget(Some(&cancel));
        let changed = receipt
            .preview()
            .filter(|(_, before, after)| !crate::table_data::same_value(before, after))
            .count();
        let summary = l10n::tf(
            "data_page.paste_summary",
            &[
                ("first", self.grid_row_number(target.first_row).to_string()),
                (
                    "last",
                    self.grid_row_number(target.first_row + rows - 1)
                        .to_string(),
                ),
                ("rows", rows.to_string()),
                ("columns", columns.to_string()),
                ("changes", changed.to_string()),
            ],
        );
        let gap = crate::layout::gap(crate::layout::Gap::Sm);
        let content = gtk::Box::new(gtk::Orientation::Vertical, gap);
        content.set_margin_top(gap);
        content.set_margin_bottom(gap);
        content.set_margin_start(gap);
        content.set_margin_end(gap);
        dialog.set_child(Some(&content));
        let summary_label = gtk::Label::new(Some(&summary));
        summary_label.set_wrap(true);
        content.append(&summary_label);
        if null_marker {
            let warning = gtk::Label::new(Some(l10n::t("data_page.paste_null_warning")));
            warning.set_wrap(true);
            content.append(&warning);
        }

        // The preview uses the receipt's typed values. Only the presentation is
        // shortened for large values. Confirmation still applies the full receipt.
        let names = self.columns.borrow();
        let mut lines = String::new();
        for (identity, before, after) in receipt.preview() {
            let (row, column) = self
                .candidate_position(identity)
                .ok_or_else(|| message("data_page.clipboard_stale"))?;
            lines.push_str(&format!(
                "{} · {}: {} → {}\n",
                self.grid_row_number(row),
                names[column].name,
                preview_value(before),
                preview_value(after)
            ));
        }
        let values = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .build();
        values.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.paste_values",
        ))]);
        values.buffer().set_text(&lines);
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_height(crate::layout::metrics().table_grid_row_height * 6)
            .vexpand(true)
            .child(&values)
            .build();
        content.append(&scroll);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, gap);
        actions.set_halign(gtk::Align::End);
        actions.append(&cancel);
        actions.append(&stage);
        content.append(&actions);
        let window = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let window = dialog.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(window) = window.upgrade()
            {
                window.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        dialog.add_controller(keys);
        let weak = Rc::downgrade(self);
        let window = dialog.downgrade();
        let stamp = target.context.stamp;
        let receipt = Rc::new(RefCell::new(Some(receipt)));
        let staged = Rc::clone(&receipt);
        stage.connect_clicked(move |_| {
            let staged = staged.borrow_mut().take();
            if let (Some(page), Some(receipt)) = (weak.upgrade(), staged) {
                let result = target
                    .context
                    .check(&page)
                    .and_then(|()| page.apply_cell_candidates(receipt));
                page.report_grid_result(result);
            }
            if let Some(window) = window.upgrade() {
                window.close();
            }
        });
        let weak = Rc::downgrade(self);
        dialog.connect_close_request(move |dialog| {
            receipt.borrow_mut().take();
            if let Some(page) = weak.upgrade()
                && page.clipboard.preview.upgrade().as_ref() == Some(dialog)
            {
                page.clipboard.preview.set(None);
                page.restore_paste_focus(stamp);
            }
            glib::Propagation::Proceed
        });
        self.clipboard.preview.set(Some(&dialog));
        dialog.present();
        Ok(())
    }

    fn single_cell(&self) -> Result<(usize, usize), String> {
        self.selected_revert_cell()
            .ok_or_else(|| message("data_page.clipboard_single"))
    }

    fn filter_by_cell(&self, row: usize, column: usize) -> Result<Condition, String> {
        if !self.tool_available(TopTool::Filter) {
            return Err(message("data_page.browse_unsupported"));
        }
        let draft = self.draft.borrow();
        let draft = draft
            .as_ref()
            .ok_or_else(|| message("data_page.st_no_table"))?;
        let body = clipboard_value(self.read_value(draft, row, column)?)?;
        let fields = self.columns.borrow();
        let field = &fields[column];
        let operator = if body.is_none() {
            Operator::IsNull
        } else {
            Operator::Eq
        };
        if let Some(text) = body.as_deref() {
            crate::browse_view::condition_value(field, operator, text)?;
        }
        Ok(Condition {
            column: field.name.clone(),
            operator,
            value: body,
        })
    }

    fn check_grid_command(&self, command: Command) -> Result<(), String> {
        if self.has_active_edit() {
            return Err(message("data_page.edit_pending"));
        }
        if matches!(
            self.state.get(),
            DataState::Idle | DataState::Loading | DataState::Disconnected
        ) || self.draft.borrow().is_none()
            || self.loading_page.get()
        {
            return Err(self.row_ops_reason());
        }
        match command {
            Command::Copy | Command::CopyRows | Command::CopyInsert => {
                self.check_copy_selection(command)?;
            }
            Command::Paste => {
                self.paste_available()?;
            }
            Command::Filter => {
                let (row, column) = self.single_cell()?;
                self.filter_by_cell(row, column)?;
            }
            Command::Edit | Command::OpenEditor | Command::SetNull | Command::RevertCell => {
                let (row, column) = self.single_cell()?;
                if let Some(reason) = self.edit_block_reason(row, column) {
                    return Err(reason);
                }
                if command == Command::SetNull && !self.columns.borrow()[column].nullable {
                    return Err(l10n::tf(
                        "data_page.col_not_null_short",
                        &[("column", self.columns.borrow()[column].name.clone())],
                    ));
                }
                if command == Command::RevertCell && !self.cell_has_local_change(row, column) {
                    return Err(message("data_page.no_pending_changes"));
                }
            }
            Command::Details if !self.detail_available() => {
                return Err(message("data_page.detail_need_selection"));
            }
            Command::Delete if !self.delete_available() => {
                return Err(if self.delete_needs_refresh() {
                    message("data_page.row_refresh_before_edit")
                } else {
                    self.row_ops_reason()
                });
            }
            Command::RevertRows if !self.can_revert_rows(&self.selected_rows()) => {
                return Err(self.row_ops_reason());
            }
            _ => {}
        }
        Ok(())
    }

    fn check_copy_selection(&self, command: Command) -> Result<(), String> {
        // Exact encoding (and its byte budget) is checked on activation. Menu
        // availability only inspects the bounded selection and the loaded values.
        let (rows, columns) = self.copy_selection(command)?;
        let draft = self.draft.borrow();
        let draft = draft
            .as_ref()
            .ok_or_else(|| message("data_page.st_no_table"))?;
        for row in rows {
            for &column in &columns {
                let value = self.read_value(draft, row, column)?;
                check_copy_value(value, command == Command::CopyInsert)
                    .map_err(|error| self.cell_candidate_error(row, column, error))?;
            }
        }
        Ok(())
    }

    fn cell_has_local_change(&self, row: usize, column: usize) -> bool {
        if self.insert_index() == Some(row) {
            return self
                .insert
                .borrow()
                .as_ref()
                .and_then(|draft| draft.cells().get(column))
                .is_some_and(|cell| cell.mode != super::InsertMode::Omit);
        }
        self.draft
            .borrow()
            .as_ref()
            .and_then(|draft| draft.rows().get(row))
            .is_some_and(|row| row.dirty[column])
    }

    fn report_grid_result(&self, result: Result<(), String>) {
        if let Err(reason) = result {
            self.set_status(&reason, "warning");
        }
    }

    fn run_grid_command(self: &Rc<Self>, command: Command) -> Result<(), String> {
        self.check_grid_command(command)?;
        match command {
            Command::Copy | Command::CopyRows | Command::CopyInsert => self.copy_grid(command)?,
            Command::Paste => self.start_paste()?,
            Command::Edit => self.focus_selected_grid_cell(true),
            Command::OpenEditor => {
                let (row, column, label) = self
                    .selected_cell()
                    .ok_or_else(|| message("data_page.clipboard_stale"))?;
                self.open_editor(row, column, label.upcast_ref());
            }
            Command::SetNull => {
                let (row, column) = self.single_cell()?;
                if self.insert_index() == Some(row) {
                    self.edit_insert(column, super::FullValue::Null)?;
                } else {
                    self.apply_cell_null(row, column)?;
                }
            }
            Command::Filter => {
                let (row, column) = self.single_cell()?;
                let condition = self.filter_by_cell(row, column)?;
                if self.active_tool.get() != Some(TopTool::Filter) {
                    self.open_filter_panel();
                }
                self.append_condition_row(Some(&condition));
                self.condition_draft_changed();
            }
            Command::RevertCell => {
                let (row, column) = self.single_cell()?;
                self.revert_cell(row, column);
            }
            Command::Details => self.toggle_detail_view(),
            Command::RevertRows => self.revert_rows(&self.selected_rows()),
            Command::Delete => self.delete_selected_row(),
        }
        Ok(())
    }

    pub(super) fn add_grid_commands(self: &Rc<Self>, actions: &gio::SimpleActionGroup) {
        for (name, command) in [
            ("open-editor", Command::OpenEditor),
            ("revert-cell", Command::RevertCell),
            ("revert-row", Command::RevertRows),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(page) = weak.upgrade() {
                    page.report_grid_result(page.run_grid_command(command));
                }
            });
            actions.add_action(&action);
        }
    }

    pub(super) fn run_clipboard_shortcut(self: &Rc<Self>, paste: bool) -> bool {
        let mode = self.selection_summary().0;
        let command = match (paste, mode) {
            (true, _) => Command::Paste,
            (false, SelectionMode::Cells) => Command::Copy,
            (false, SelectionMode::Rows) => Command::CopyRows,
            (false, SelectionMode::None) => return false,
        };
        self.report_grid_result(self.run_grid_command(command));
        true
    }

    pub(super) fn run_grid_edit(self: &Rc<Self>) {
        if self.selection_summary() == (SelectionMode::Cells, 1) {
            self.report_grid_result(self.run_grid_command(Command::Edit));
        }
    }

    pub(super) fn show_grid_menu(self: &Rc<Self>, x: f64, y: f64) {
        let (mode, _) = self.selection_summary();
        let (label, commands): (_, &[&[Command]]) = match mode {
            SelectionMode::Cells => (
                "data_page.cell_menu",
                &[
                    &[
                        Command::Copy,
                        Command::Paste,
                        Command::Edit,
                        Command::OpenEditor,
                        Command::SetNull,
                    ],
                    &[Command::Filter, Command::RevertCell],
                ],
            ),
            SelectionMode::Rows => (
                "data_page.row_menu_label",
                &[
                    &[Command::CopyRows, Command::CopyInsert],
                    &[Command::Details, Command::RevertRows],
                    &[Command::Delete],
                ],
            ),
            SelectionMode::None => return,
        };
        let Some(context) = GridContext::capture(self).map(Rc::new) else {
            return;
        };
        self.close_row_menu();
        let read_only_hint = self
            .active_read_only_cause()
            .filter(|_| !self.write_outcome_unknown.get() && !self.operation_in_flight())
            .map(|cause| cause.headline());
        let mut reasons = Vec::new();
        let mut sections: Vec<Vec<_>> = commands
            .iter()
            .map(|section| {
                section
                    .iter()
                    .map(|&command| {
                        let reason = self.check_grid_command(command).err().map(|reason| {
                            if let Some(hint) = read_only_hint
                                && command.requires_write_access()
                            {
                                hint.to_owned()
                            } else {
                                reason
                            }
                        });
                        let enabled = reason.is_none();
                        if let Some(reason) = reason
                            && !reasons.contains(&reason)
                        {
                            reasons.push(reason);
                        }
                        let context = Rc::clone(&context);
                        let page = Rc::downgrade(self);
                        Entry::action(
                            command.label(),
                            enabled,
                            Rc::new(move || {
                                if let Some(page) = page.upgrade() {
                                    let result = context
                                        .check(&page)
                                        .and_then(|()| page.run_grid_command(command));
                                    page.report_grid_result(result);
                                }
                            }),
                        )
                    })
                    .collect()
            })
            .collect();
        sections.push(
            reasons
                .iter()
                .map(|reason| Entry::action(reason, false, Rc::new(|| {})))
                .collect(),
        );
        let menu = ContextMenu::popup_sections(&self.grid, x, y, Some(l10n::t(label)), sections);
        let page = Rc::downgrade(self);
        let shown = Rc::downgrade(&menu);
        menu.connect_closed(move || {
            if let Some(page) = page.upgrade() {
                let mut slot = page.row_menu.borrow_mut();
                if slot
                    .as_ref()
                    .is_some_and(|current| shown.ptr_eq(&Rc::downgrade(current)))
                {
                    slot.take();
                }
            }
        });
        self.row_menu.replace(Some(menu));
    }
}

fn message(key: &'static str) -> String {
    l10n::t(key).to_owned()
}

pub(crate) fn check_copy_value(value: &ColumnValue, insert: bool) -> Result<usize, String> {
    if value.truncated {
        return Err(message("data_page.clipboard_incomplete"));
    }
    let size = match (ValueKind::try_from(value.kind), &value.value) {
        (Ok(ValueKind::Null), _)
        | (Ok(ValueKind::Bool), Some(Value::BoolValue(_)))
        | (Ok(ValueKind::Int64), Some(Value::Int64Value(_)))
        | (Ok(ValueKind::Uint64), Some(Value::Uint64Value(_)))
        | (Ok(ValueKind::Date), Some(Value::DateValue(_)))
        | (Ok(ValueKind::Time), Some(Value::TimeValue(_)))
        | (Ok(ValueKind::Datetime), Some(Value::DatetimeValue(_)))
        | (Ok(ValueKind::Timestamp), Some(Value::TimestampValue(_))) => 0,
        (Ok(ValueKind::Float64), Some(Value::Float64Value(number)))
            if insert || number.is_finite() =>
        {
            0
        }
        (Ok(ValueKind::Decimal), Some(Value::DecimalValue(number))) => number
            .unscaled_value
            .len()
            .saturating_add(number.scale.unsigned_abs() as usize),
        (Ok(ValueKind::Text), Some(Value::TextValue(text)))
        | (Ok(ValueKind::Json), Some(Value::JsonValue(text)))
        | (Ok(ValueKind::Uuid), Some(Value::UuidValue(text)))
            if !text.contains('\0') =>
        {
            text.len()
        }
        // The existing INSERT formatter adds a loss comment for BLOB and
        // non-finite values. Exact TSV refuses both.
        (Ok(ValueKind::Bytes), Some(Value::BytesValue(bytes))) if insert => bytes.len(),
        _ => return Err(message("data_page.clipboard_incomplete")),
    };
    if size > MAX_FIELD {
        return Err(tsv::Error::FieldSize.message());
    }
    Ok(size)
}

pub(crate) fn clipboard_value(value: &ColumnValue) -> Result<Option<String>, String> {
    check_copy_value(value, false)?;
    if value.kind == ValueKind::Null as i32 {
        return Ok(None);
    }
    let text = edit_text(value);
    if text.len() > MAX_FIELD {
        return Err(tsv::Error::FieldSize.message());
    }
    Ok(Some(text))
}

pub(crate) fn preview_value(value: &ColumnValue) -> String {
    if value.kind == ValueKind::Null as i32 {
        return "NULL".to_owned();
    }
    let text = edit_text(value);
    let mut chars = text.chars();
    let display: String = chars
        .by_ref()
        .take(120)
        .flat_map(char::escape_debug)
        .collect();
    if chars.next().is_some() {
        format!("\"{display}…\"")
    } else {
        format!("\"{display}\"")
    }
}

pub(crate) async fn read_clipboard(clipboard: &gdk::Clipboard) -> Result<Vec<u8>, String> {
    let (stream, _) = clipboard
        .read_future(&[TEXT_MIME, "text/plain"], glib::Priority::DEFAULT)
        .await
        .map_err(|_| message("data_page.clipboard_read"))?;
    let mut bytes = Vec::new();
    loop {
        let block = stream
            .read_bytes_future(
                (MAX_BYTES + 1 - bytes.len()).min(16 * 1024),
                glib::Priority::DEFAULT,
            )
            .await
            .map_err(|_| message("data_page.clipboard_read"))?;
        if block.is_empty() {
            return Ok(bytes);
        }
        bytes.extend_from_slice(block.as_ref());
        if bytes.len() > MAX_BYTES {
            return Err(tsv::Error::Bytes.message());
        }
    }
}
