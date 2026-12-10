//! Sparse local edits over a single execution's append-only result rows.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use prost::Message;

use crate::backend::query::{CellView, RowView, format_cell};
use crate::backend::table::TableColumn;
use crate::l10n;
use crate::proto::common::v1::{ColumnValue, ValueKind, column_value::Value};
use crate::proto::services::v1::{
    ChangeOutcome, ColumnChange, InsertRow, ObjectRef, PrimaryKeyValue, RowChangeResult, RowDelete,
    RowKey, RowUpdate,
};
use crate::results::RowStore;
use crate::table_data::history::{Delta, History, RowId, WORKSPACE_BYTES};
use crate::table_data::{
    ChangeBatch, ChangeTarget, InsertCellView, InsertDraft, InsertEditorInitial, RiskAssessment,
    RowFailure, edit_text, null_value, parse_cell_input, same_value,
};

/// Each edited row pins its original shared record. New batches can grow the
/// store but cannot change any of its existing slots or their identities.
struct DraftRow {
    original: Rc<RowView>,
    changes: BTreeMap<usize, ColumnValue>,
    deleted: bool,
}

struct ValidatedCell {
    row: usize,
    id: RowId,
    column: usize,
    before: ColumnValue,
    value: ColumnValue,
}

/// Typed candidate bound to one execution's draft and local revision.
pub(crate) struct ValidatedCells {
    workspace: u64,
    revision: u64,
    cells: Vec<ValidatedCell>,
}

impl ValidatedCells {
    pub(crate) fn preview(
        &self,
    ) -> impl Iterator<Item = (usize, usize, &ColumnValue, &ColumnValue)> {
        self.cells
            .iter()
            .map(|cell| (cell.row, cell.column, &cell.before, &cell.value))
    }
}

/// Each execution owns its own edit state and overlays only modified fields.
/// The result store remains the original source of unchanged rows and values.
pub struct ResultEdit {
    pub object: ObjectRef,
    /// Exactly one proven base column for each output position.
    pub columns: Vec<TableColumn>,
    pub primary_key: Vec<String>,
    key_columns: Vec<usize>,
    store: RowStore,
    rows: RefCell<BTreeMap<RowId, DraftRow>>,
    removed: RefCell<BTreeSet<RowId>>,
    allow_delete: Cell<bool>,
    insert: RefCell<Option<(RowId, InsertDraft)>>,
    next_insert: Cell<u64>,
    history: History,
    history_evicted: Cell<bool>,
}

impl ResultEdit {
    /// Attach to the same original row store the reader uses, without walking
    /// it. The caller must already have established result and table identity.
    pub(crate) fn build(
        object: ObjectRef,
        columns: Vec<TableColumn>,
        primary_key: Vec<String>,
        store: RowStore,
    ) -> Self {
        let key_columns = primary_key
            .iter()
            .filter_map(|key| columns.iter().position(|column| column.name == *key))
            .collect();
        Self {
            object,
            columns,
            primary_key,
            key_columns,
            store,
            rows: RefCell::default(),
            removed: RefCell::default(),
            allow_delete: Cell::new(false),
            insert: RefCell::default(),
            next_insert: Cell::new(u64::MAX),
            history: History::default(),
            history_evicted: Cell::new(false),
        }
    }

    pub(crate) fn set_delete_allowed(&self, allowed: bool) {
        self.allow_delete.set(allowed);
    }

    pub(crate) fn revision(&self) -> u64 {
        self.history.revision.get()
    }

    pub(crate) fn draft_revision(&self) -> (u64, u64) {
        (self.history.workspace, self.revision())
    }

    pub(crate) fn take_history_evicted(&self) -> bool {
        self.history_evicted.replace(false)
    }

    fn record(&self, changes: Vec<Delta>) {
        if self.history.record(changes) {
            self.history_evicted.set(true);
        }
    }

    /// A result index here is an immutable source slot of the shared row
    /// store. The grid maps displayed positions (which can include a draft
    /// insert) back to these slots before calling the model.
    fn original(&self, index: usize) -> Result<(RowId, Rc<RowView>), String> {
        let row = self.store.row_at(index).ok_or_else(stale)?;
        let id = row_id(index);
        if self.removed.borrow().contains(&id) {
            return Err(l10n::t("data_page.row_removed").to_owned());
        }
        if self.key_columns.is_empty()
            || self.key_columns.len() != self.primary_key.len()
            || row.values.len() != self.columns.len()
            || row.cells.len() != self.columns.len()
            || row
                .values
                .iter()
                .zip(&row.cells)
                .any(|(value, view)| view.truncated || !complete_value(value))
            || self
                .key_columns
                .iter()
                .any(|&column| row.values[column].kind == ValueKind::Null as i32)
        {
            return Err(l10n::t("tabs.query_edit_row_incomplete").to_owned());
        }
        if self
            .rows
            .borrow()
            .get(&id)
            .is_some_and(|draft| !Rc::ptr_eq(&draft.original, &row))
        {
            return Err(stale());
        }
        Ok((id, row))
    }

    pub(crate) fn can_edit_row(&self, index: usize) -> bool {
        self.original(index)
            .is_ok_and(|(id, _)| !self.rows.borrow().get(&id).is_some_and(|row| row.deleted))
    }

    pub(crate) fn can_delete_row(&self, index: usize) -> bool {
        self.allow_delete.get() && self.can_edit_row(index)
    }

    pub(crate) fn is_removed(&self, index: usize) -> bool {
        self.removed.borrow().contains(&row_id(index))
    }

    /// Sorted source offsets of confirmed deletes, for loaded-row export.
    pub(crate) fn removed_indices(&self) -> Vec<usize> {
        self.removed
            .borrow()
            .iter()
            .copied()
            .map(row_index)
            .collect()
    }

    pub fn dirty_rows(&self) -> usize {
        self.rows.borrow().len() + usize::from(self.has_insert())
    }

    pub fn pending(&self) -> usize {
        self.dirty_rows()
    }

    pub fn risk(&self) -> RiskAssessment {
        let rows = self.rows.borrow();
        let deletes = rows.values().filter(|row| row.deleted).count();
        RiskAssessment {
            updates: rows.len() - deletes,
            deletes,
        }
    }

    pub fn has_insert(&self) -> bool {
        self.insert.borrow().is_some()
    }

    pub(crate) fn insert_id(&self) -> Option<RowId> {
        self.insert.borrow().as_ref().map(|(id, _)| *id)
    }

    pub fn row_flags(&self, row: usize) -> Option<(bool, Vec<bool>)> {
        let original = self.store.row_at(row)?;
        let id = row_id(row);
        if self.is_removed(row) {
            return Some((true, vec![false; original.values.len()]));
        }
        let rows = self.rows.borrow();
        let draft = rows.get(&id)?;
        let flags = (0..self.columns.len())
            .map(|column| draft.changes.contains_key(&column))
            .collect();
        Some((draft.deleted, flags))
    }

    pub fn dirty_indices(&self) -> Vec<usize> {
        self.rows.borrow().keys().copied().map(row_index).collect()
    }

    pub fn current_values(&self, row: usize) -> Option<Vec<ColumnValue>> {
        let original = self.store.row_at(row)?;
        let mut values = original.values.clone();
        if let Some(draft) = self.rows.borrow().get(&row_id(row)) {
            for (&column, value) in &draft.changes {
                values[column] = value.clone();
            }
        }
        Some(values)
    }

    /// Read only one overlay cell when binding a virtualized grid item.
    pub(crate) fn display_cell(&self, row: usize, column: usize) -> Option<CellView> {
        if let Some(value) = self
            .rows
            .borrow()
            .get(&row_id(row))
            .and_then(|draft| draft.changes.get(&column))
        {
            return Some(format_cell(value));
        }
        self.store.row_at(row)?.cells.get(column).cloned()
    }

    /// Return the original shared record for an unchanged row. Whole-row
    /// materialization of edited fields is limited to explicit consumers.
    pub fn row_view(&self, row: usize) -> Option<Rc<RowView>> {
        let original = self.store.row_at(row)?;
        let rows = self.rows.borrow();
        let Some(draft) = rows.get(&row_id(row)) else {
            return Some(original);
        };
        if draft.changes.is_empty() {
            return Some(original);
        }
        Some(Rc::new(overlay(draft)))
    }

    pub fn set_text(&self, row: usize, column: usize, text: &str) -> Result<(), String> {
        self.stage_one(row, column, Some(text))
    }

    pub fn set_null(&self, row: usize, column: usize) -> Result<(), String> {
        self.stage_one(row, column, None)
    }

    fn stage_one(&self, row: usize, column: usize, text: Option<&str>) -> Result<(), String> {
        let validated = self.validate([(row, column, text)], false)?;
        self.stage_cells(validated)?;
        Ok(())
    }

    /// Resolve and type-check an entire clipboard candidate before any mutation.
    pub(crate) fn validate_cells<'a>(
        &self,
        candidates: impl IntoIterator<Item = (usize, usize, Option<&'a str>)>,
    ) -> Result<ValidatedCells, String> {
        self.validate(candidates, true)
    }

    fn validate<'a>(
        &self,
        candidates: impl IntoIterator<Item = (usize, usize, Option<&'a str>)>,
        explicit_null: bool,
    ) -> Result<ValidatedCells, String> {
        let mut seen = BTreeSet::new();
        let mut cells = Vec::new();
        let mut bytes = 0usize;
        for (row, column, text) in candidates {
            if !seen.insert((row, column)) {
                return Err(stale());
            }
            let validated = (|| {
                let (id, original) = self.original(row)?;
                let spec = self.columns.get(column).ok_or_else(stale)?;
                if let Some(reason) = spec.type_not_editable_reason() {
                    return Err(reason);
                }
                let rows = self.rows.borrow();
                let draft = rows.get(&id);
                if draft.is_some_and(|draft| draft.deleted) {
                    return Err(l10n::t("data_page.row_marked_deleted_comma").to_owned());
                }
                let before = draft
                    .and_then(|draft| draft.changes.get(&column))
                    .unwrap_or(&original.values[column]);
                if text.is_some_and(|text| text.len() > WORKSPACE_BYTES.saturating_sub(bytes)) {
                    return Err(undo_too_large());
                }
                let value = match text {
                    Some(text)
                        if before.kind != ValueKind::Null as i32 && text == edit_text(before) =>
                    {
                        before.clone()
                    }
                    Some(text) => parse_cell_input(text, spec)?,
                    None => null_value(),
                };
                if value.kind == ValueKind::Null as i32 {
                    if !spec.nullable || self.key_columns.contains(&column) {
                        return Err(l10n::tf(
                            "data_page.col_not_null_short",
                            &[("column", spec.name.clone())],
                        ));
                    }
                    if explicit_null && text.is_some() {
                        return Err(l10n::t("data_page.explicit_null_required").to_owned());
                    }
                }
                bytes = bytes.saturating_add(
                    std::mem::size_of::<ValidatedCell>()
                        + std::mem::size_of::<Delta>()
                        + before.encoded_len()
                        + value.encoded_len(),
                );
                History::check_undo_size(bytes)?;
                Ok(ValidatedCell {
                    row,
                    id,
                    column,
                    before: before.clone(),
                    value,
                })
            })();
            cells.push(validated.map_err(|error| {
                if explicit_null {
                    self.cell_error(row, column, error)
                } else {
                    error
                }
            })?);
        }
        Ok(ValidatedCells {
            workspace: self.history.workspace,
            revision: self.revision(),
            cells,
        })
    }

    fn cell_error(&self, row: usize, column: usize, error: String) -> String {
        l10n::tf(
            "data_page.edit_candidate_error",
            &[
                (
                    "row",
                    self.store
                        .row_at(row)
                        .map_or(row as u64 + 1, |record| record.number)
                        .to_string(),
                ),
                (
                    "column",
                    self.columns
                        .get(column)
                        .map_or_else(|| (column + 1).to_string(), |spec| spec.name.clone()),
                ),
                ("error", error),
            ],
        )
    }

    /// Establish every precondition first so applying a preview is one local
    /// action, including when a fetch appended rows while the preview was open.
    pub(crate) fn stage_cells(&self, validated: ValidatedCells) -> Result<Vec<usize>, String> {
        if validated.workspace != self.history.workspace || validated.revision != self.revision() {
            return Err(stale());
        }
        let originals = validated
            .cells
            .iter()
            .map(|cell| {
                let (id, original) = self.original(cell.row)?;
                if id != cell.id {
                    return Err(stale());
                }
                let rows = self.rows.borrow();
                let current = rows.get(&id);
                if current.is_some_and(|draft| draft.deleted) {
                    return Err(stale());
                }
                let before = current
                    .and_then(|draft| draft.changes.get(&cell.column))
                    .unwrap_or(&original.values[cell.column]);
                if !same_value(before, &cell.before) {
                    return Err(stale());
                }
                Ok(original)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut touched = BTreeSet::new();
        let mut changes = Vec::new();
        {
            let mut rows = self.rows.borrow_mut();
            for (cell, original) in validated.cells.into_iter().zip(originals) {
                if same_value(&cell.before, &cell.value) {
                    continue;
                }
                changes.push(Delta::Cell {
                    row: cell.id,
                    column: cell.column,
                    before: cell.before,
                    after_bytes: cell.value.encoded_len(),
                });
                replace_cell(&mut rows, cell.id, original, cell.column, cell.value);
                touched.insert(cell.row);
            }
        }
        self.record(changes);
        Ok(touched.into_iter().collect())
    }

    /// Mark an explicit set of original rows atomically.
    pub fn delete(&self, indices: &[usize]) -> Result<usize, String> {
        if !self.allow_delete.get() {
            return Err(l10n::t("tabs.query_edit_delete_needs_full_row").to_owned());
        }
        let indices = indices.iter().copied().collect::<BTreeSet<_>>();
        History::check_undo_size(indices.len().saturating_mul(std::mem::size_of::<Delta>()))?;
        let targets = indices
            .into_iter()
            .map(|index| self.original(index))
            .collect::<Result<Vec<_>, _>>()?;
        let mut changes = Vec::new();
        {
            let mut rows = self.rows.borrow_mut();
            for (id, original) in targets {
                let draft = rows.entry(id).or_insert_with(|| draft_row(original));
                if !std::mem::replace(&mut draft.deleted, true) {
                    changes.push(Delta::Deleted {
                        row: id,
                        before: false,
                    });
                }
            }
        }
        let count = changes.len();
        self.record(changes);
        Ok(count)
    }

    pub(crate) fn revert_cell(&self, row: usize, column: usize) -> Result<(), String> {
        let (id, original) = self.original(row)?;
        self.revert_targets([(id, original)], Some(column))?;
        Ok(())
    }

    pub(crate) fn revert_rows(&self, indices: &[usize]) -> Result<Vec<usize>, String> {
        let targets = indices
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|index| self.original(index))
            .collect::<Result<Vec<_>, _>>()?;
        self.revert_targets(targets, None)
    }

    fn revert_targets(
        &self,
        targets: impl IntoIterator<Item = (RowId, Rc<RowView>)>,
        only_column: Option<usize>,
    ) -> Result<Vec<usize>, String> {
        let mut touched = BTreeSet::new();
        let mut changes = Vec::new();
        let mut bytes = 0usize;
        {
            let rows = self.rows.borrow();
            for (id, original) in targets {
                let Some(draft) = rows.get(&id) else { continue };
                if draft.deleted && only_column.is_some() {
                    return Err(l10n::t("data_page.row_marked_deleted_comma").to_owned());
                }
                if draft.deleted {
                    let delta = Delta::Deleted {
                        row: id,
                        before: true,
                    };
                    bytes = bytes.saturating_add(delta.bytes());
                    History::check_undo_size(bytes)?;
                    changes.push(delta);
                    touched.insert(row_index(id));
                }
                for (&column, value) in &draft.changes {
                    if only_column.is_some_and(|only| column != only) {
                        continue;
                    }
                    let delta = Delta::Cell {
                        row: id,
                        column,
                        before: value.clone(),
                        after_bytes: original.values[column].encoded_len(),
                    };
                    bytes = bytes.saturating_add(delta.bytes());
                    History::check_undo_size(bytes)?;
                    changes.push(delta);
                    touched.insert(row_index(id));
                }
            }
        }
        {
            let mut rows = self.rows.borrow_mut();
            for change in &changes {
                if let Some(row) = rows.get_mut(&change.row()) {
                    match change {
                        Delta::Cell { column, .. } => {
                            row.changes.remove(column);
                        }
                        Delta::Deleted { .. } => row.deleted = false,
                        _ => {}
                    }
                }
            }
            for &index in &touched {
                remove_clean(&mut rows, row_id(index));
            }
        }
        self.record(changes);
        Ok(touched.into_iter().collect())
    }

    pub fn discard(&self) {
        self.rows.borrow_mut().clear();
        self.insert.borrow_mut().take();
        self.history.clear();
    }

    pub(crate) fn undo_available(&self) -> bool {
        self.history.available()
    }

    pub(crate) fn undo(&self) -> Vec<usize> {
        let Some(operation) = self.history.pop() else {
            return Vec::new();
        };
        let mut touched = BTreeSet::new();
        for change in operation.changes.into_iter().rev() {
            match change {
                Delta::Cell {
                    row,
                    column,
                    before,
                    ..
                } => {
                    let index = row_index(row);
                    if let Ok((_, original)) = self.original(index) {
                        replace_cell(&mut self.rows.borrow_mut(), row, original, column, before);
                        touched.insert(index);
                    }
                }
                Delta::Deleted { row, before } => {
                    let index = row_index(row);
                    if let Ok((_, original)) = self.original(index) {
                        let mut rows = self.rows.borrow_mut();
                        rows.entry(row)
                            .or_insert_with(|| draft_row(original))
                            .deleted = before;
                        remove_clean(&mut rows, row);
                        touched.insert(index);
                    }
                }
                Delta::Added { row } => {
                    if self.insert_id() == Some(row) {
                        self.insert.borrow_mut().take();
                    }
                }
                Delta::InsertMode {
                    row,
                    column,
                    before,
                    ..
                } => {
                    if let Some((id, draft)) = self.insert.borrow_mut().as_mut()
                        && *id == row
                    {
                        draft.replace_mode(column, before);
                    }
                }
                Delta::RemovedInsert { row, before } => {
                    self.insert.replace(Some((row, *before)));
                }
            }
        }
        touched.into_iter().collect()
    }

    pub fn can_insert(&self) -> bool {
        !self.has_insert()
    }

    pub fn begin_insert(&self) -> Result<(), String> {
        if self.has_insert() {
            return Err(l10n::t("data_page.insert_exists").to_owned());
        }
        // Insert identities occupy the high end of the workspace's ID range,
        // independently of the reader's append-only original row identities.
        let next = self.next_insert.get();
        let id = RowId(next);
        self.next_insert.set(next.saturating_sub(1));
        self.insert
            .replace(Some((id, InsertDraft::new(self.columns.clone()))));
        self.record(vec![Delta::Added { row: id }]);
        Ok(())
    }

    pub fn insert_cell_view(&self, column: usize) -> Option<InsertCellView> {
        let insert = self.insert.borrow();
        let (_, insert) = insert.as_ref()?;
        insert.cells().get(column)?;
        Some(insert.view(column))
    }

    pub(crate) fn insert_initial(&self, column: usize) -> Option<InsertEditorInitial> {
        let insert = self.insert.borrow();
        let (_, insert) = insert.as_ref()?;
        Some(insert.cells().get(column)?.editor_initial())
    }

    pub fn set_insert_text(&self, column: usize, text: &str) -> Result<(), String> {
        self.edit_insert(column, text.len(), |draft| {
            draft.set_explicit_text(column, text)
        })
    }

    pub fn set_insert_null(&self, column: usize) -> Result<(), String> {
        self.edit_insert(column, 0, |draft| draft.set_null(column))
    }

    pub(crate) fn set_insert_omit(&self, column: usize) -> Result<(), String> {
        self.edit_insert(column, 0, |draft| draft.set_omit(column))
    }

    fn edit_insert(
        &self,
        column: usize,
        after_bytes: usize,
        change: impl FnOnce(&mut InsertDraft) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut insert = self.insert.borrow_mut();
        let Some((row, insert)) = insert.as_mut() else {
            return Err(l10n::t("data_page.insert_none_re").to_owned());
        };
        let before = &insert.cells().get(column).ok_or_else(stale)?.mode;
        let delta = Delta::InsertMode {
            row: *row,
            column,
            before: before.clone(),
            after_bytes,
        };
        History::check_undo_size(delta.bytes())?;
        change(insert)?;
        if let Delta::InsertMode { before, .. } = &delta
            && *before != insert.cells()[column].mode
        {
            self.record(vec![delta]);
        }
        Ok(())
    }

    pub(crate) fn revert_insert(&self) -> Result<(), String> {
        let mut insert = self.insert.borrow_mut();
        let Some((_, draft)) = insert.as_ref() else {
            return Ok(());
        };
        History::check_undo_size(std::mem::size_of::<Delta>() + draft.undo_bytes())?;
        if let Some((row, before)) = insert.take() {
            self.record(vec![Delta::RemovedInsert {
                row,
                before: Box::new(before),
            }]);
        }
        Ok(())
    }

    pub(crate) fn settle_insert(&self) {
        if let Some((id, _)) = self.insert.borrow_mut().take() {
            self.history.forget_rows(&BTreeSet::from([id]));
        }
    }

    /// Freeze only changed rows. The write key and comparison values always
    /// come from the original typed result, including for a changed key cell.
    pub fn batch(&self) -> Result<(ChangeBatch, Option<InsertRow>), String> {
        let ids = self.rows.borrow().keys().copied().collect::<Vec<_>>();
        let mut batch = ChangeBatch::default();
        let mut deletes = Vec::new();
        for id in ids {
            let row = row_index(id);
            let (_, original) = self.original(row)?;
            let rows = self.rows.borrow();
            let draft = rows.get(&id).ok_or_else(stale)?;
            let key = Some(self.original_key(&original));
            let original_values = self
                .columns
                .iter()
                .zip(&original.values)
                .map(|(column, value)| ColumnChange {
                    column: column.name.clone(),
                    value: Some(value.clone()),
                })
                .collect();
            if draft.deleted {
                if !self.allow_delete.get() {
                    return Err(l10n::t("tabs.query_edit_delete_needs_full_row").to_owned());
                }
                batch.deletes.push(RowDelete {
                    key,
                    expected_rows_affected: 1,
                    original_values,
                });
                deletes.push(ChangeTarget { row, delete: true });
            } else {
                let changes = draft
                    .changes
                    .iter()
                    .map(|(&column, value)| ColumnChange {
                        column: self.columns[column].name.clone(),
                        value: Some(value.clone()),
                    })
                    .collect();
                batch.updates.push(RowUpdate {
                    key,
                    changes,
                    expected_rows_affected: 1,
                    original_values,
                });
                batch.targets.push(ChangeTarget { row, delete: false });
            }
        }
        batch.targets.extend(deletes);
        let insert = self
            .insert
            .borrow()
            .as_ref()
            .map(|(_, draft)| draft.to_row())
            .transpose()?;
        Ok((batch, insert))
    }

    fn original_key(&self, row: &RowView) -> RowKey {
        let values = self
            .primary_key
            .iter()
            .zip(&self.key_columns)
            .map(|(name, &index)| PrimaryKeyValue {
                column: name.clone(),
                value: Some(row.values[index].clone()),
            })
            .collect();
        RowKey { values }
    }

    /// Settle only unambiguous applied entries. Source slots stay stable even
    /// for confirmed deletes, which are retained as read-only tombstones.
    pub fn apply_results(
        &self,
        batch: &ChangeBatch,
        results: &[RowChangeResult],
    ) -> Vec<RowFailure> {
        let mut by_index = BTreeMap::new();
        for result in results {
            by_index
                .entry(result.change_index)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(result));
        }
        let mut failures = Vec::new();
        let mut confirmed = BTreeSet::new();
        for (index, target) in batch.targets.iter().enumerate() {
            let id = row_id(target.row);
            let Ok((_, original)) = self.original(target.row) else {
                continue;
            };
            let result = by_index.get(&(index as u32)).copied().flatten();
            if result.is_some_and(|result| {
                result.rows_affected == 1
                    && ChangeOutcome::try_from(result.outcome) == Ok(ChangeOutcome::Applied)
            }) {
                let draft = self.rows.borrow_mut().remove(&id);
                if let Some(draft) = draft {
                    confirmed.insert(id);
                    if target.delete {
                        self.removed.borrow_mut().insert(id);
                    } else {
                        self.store.replace(target.row, overlay(&draft));
                    }
                }
            } else {
                let gone = result.is_some_and(|r| {
                    ChangeOutcome::try_from(r.outcome) == Ok(ChangeOutcome::RowNotFound)
                });
                failures.push(RowFailure {
                    number: original.number,
                    code: if gone {
                        "table_data.row_deleted"
                    } else {
                        "table_data.rows_affected_mismatch"
                    }
                    .to_owned(),
                    message: result
                        .and_then(|r| (!r.message.trim().is_empty()).then(|| r.message.clone()))
                        .unwrap_or_else(|| {
                            l10n::t(if gone {
                                "data_page.target_row_gone"
                            } else {
                                "data_page.affected_mismatch"
                            })
                            .to_owned()
                        }),
                });
            }
        }
        self.history.forget_rows(&confirmed);
        failures
    }
}

fn row_id(index: usize) -> RowId {
    RowId(index as u64 + 1)
}

fn row_index(id: RowId) -> usize {
    (id.0 - 1) as usize
}

fn draft_row(original: Rc<RowView>) -> DraftRow {
    DraftRow {
        original,
        changes: BTreeMap::new(),
        deleted: false,
    }
}

fn overlay(draft: &DraftRow) -> RowView {
    let mut view = (*draft.original).clone();
    for (&column, value) in &draft.changes {
        view.cells[column] = format_cell(value);
        view.values[column] = value.clone();
    }
    view
}

fn replace_cell(
    rows: &mut BTreeMap<RowId, DraftRow>,
    id: RowId,
    original: Rc<RowView>,
    column: usize,
    value: ColumnValue,
) {
    let draft = rows.entry(id).or_insert_with(|| draft_row(original));
    if same_value(&value, &draft.original.values[column]) {
        draft.changes.remove(&column);
    } else {
        draft.changes.insert(column, value);
    }
    remove_clean(rows, id);
}

fn remove_clean(rows: &mut BTreeMap<RowId, DraftRow>, id: RowId) {
    if rows
        .get(&id)
        .is_some_and(|draft| !draft.deleted && draft.changes.is_empty())
    {
        rows.remove(&id);
    }
}

fn complete_value(value: &ColumnValue) -> bool {
    !value.truncated
        && match (ValueKind::try_from(value.kind), &value.value) {
            (Ok(ValueKind::Null), None)
            | (Ok(ValueKind::Bool), Some(Value::BoolValue(_)))
            | (Ok(ValueKind::Int64), Some(Value::Int64Value(_)))
            | (Ok(ValueKind::Uint64), Some(Value::Uint64Value(_)))
            | (Ok(ValueKind::Decimal), Some(Value::DecimalValue(_)))
            | (Ok(ValueKind::Text), Some(Value::TextValue(_)))
            | (Ok(ValueKind::Bytes), Some(Value::BytesValue(_)))
            | (Ok(ValueKind::Date), Some(Value::DateValue(_)))
            | (Ok(ValueKind::Time), Some(Value::TimeValue(_)))
            | (Ok(ValueKind::Datetime), Some(Value::DatetimeValue(_)))
            | (Ok(ValueKind::Timestamp), Some(Value::TimestampValue(_)))
            | (Ok(ValueKind::Json), Some(Value::JsonValue(_)))
            | (Ok(ValueKind::Uuid), Some(Value::UuidValue(_))) => true,
            (Ok(ValueKind::Float64), Some(Value::Float64Value(number))) => number.is_finite(),
            _ => false,
        }
}

fn stale() -> String {
    l10n::t("data_page.stale_edit_target").to_owned()
}

fn undo_too_large() -> String {
    l10n::t("data_page.undo_too_large").to_owned()
}

#[cfg(test)]
mod tests {
    use super::ResultEdit;
    use crate::backend::query::{CellStyle, CellView, RowView};
    use crate::backend::table::TableColumn;
    use crate::column_info::ColumnDefaultState;
    use crate::proto::common::v1::{ColumnValue, ValueKind, column_value};
    use crate::proto::services::v1::{ObjectKind, ObjectRef};

    fn int(value: i64) -> ColumnValue {
        ColumnValue {
            kind: ValueKind::Int64 as i32,
            value: Some(column_value::Value::Int64Value(value)),
            truncated: false,
            original_type_name: "integer".to_owned(),
        }
    }

    fn text(value: &str) -> ColumnValue {
        ColumnValue {
            kind: ValueKind::Text as i32,
            value: Some(column_value::Value::TextValue(value.to_owned())),
            truncated: false,
            original_type_name: "text".to_owned(),
        }
    }

    fn column(name: &str, ordinal: u32, primary: bool) -> TableColumn {
        TableColumn {
            name: name.to_owned(),
            ordinal,
            kind: if primary {
                crate::proto::common::v1::ColumnTypeKind::ColumnTypeInteger
            } else {
                crate::proto::common::v1::ColumnTypeKind::ColumnTypeText
            },
            type_label: if primary { "integer" } else { "text" }.to_owned(),
            nullable: true,
            unsigned: false,
            with_time_zone: false,
            scale: None,
            default_value: ColumnDefaultState::Unknown,
            character_set: None,
            collation: None,
            primary_key_position: primary.then_some(1),
        }
    }

    fn row(number: u64, values: Vec<ColumnValue>) -> RowView {
        RowView {
            number,
            cells: values
                .iter()
                .map(|_| CellView {
                    text: String::new(),
                    style: CellStyle::Normal,
                    tooltip: String::new(),
                    truncated: false,
                })
                .collect(),
            values,
        }
    }

    fn object() -> ObjectRef {
        ObjectRef {
            session_id: "sess".to_owned(),
            catalog: "main".to_owned(),
            schema: String::new(),
            name: "users".to_owned(),
            kind: ObjectKind::Table as i32,
        }
    }

    fn edit() -> ResultEdit {
        let store = crate::results::RowStore::default();
        store.append([
            row(1, vec![int(1), text("张三")]),
            row(2, vec![int(2), text("李四")]),
        ]);
        let edit = build(store);
        edit.set_delete_allowed(true);
        edit
    }

    fn build(store: crate::results::RowStore) -> ResultEdit {
        ResultEdit::build(
            object(),
            vec![column("id", 0, true), column("name", 1, false)],
            vec!["id".to_owned()],
            store,
        )
    }

    #[test]
    fn append_keeps_originals_drafts_and_atomic_undo() {
        let edit = edit();
        let first = edit.store.row_at(0).expect("original row");
        assert!(std::rc::Rc::ptr_eq(
            &first,
            &edit.row_view(0).expect("unaltered shared row"),
        ));
        let validated = edit
            .validate_cells([(0, 1, Some("王五")), (1, 1, Some("孙六"))])
            .expect("paste candidate");
        edit.store.append([row(3, vec![int(3), text("追加")])]);
        assert_eq!(edit.stage_cells(validated).expect("stage paste"), [0, 1]);
        assert_eq!(edit.rows.borrow().len(), 2);
        assert_eq!(edit.store.row_at(0).expect("first").values[1], text("张三"));
        assert_eq!(edit.row_view(0).expect("overlay").values[1], text("王五"));
        edit.delete(&[1]).expect("mark deletion");
        edit.store.append([row(4, vec![int(4), text("再追加")])]);
        assert_eq!(edit.row_flags(1), Some((true, vec![false, true])));
        assert_eq!(edit.undo(), [1]);
        assert_eq!(edit.row_view(1).expect("restored").values[1], text("孙六"));
        assert_eq!(edit.undo(), [0, 1]);
        assert!(edit.rows.borrow().is_empty());
        assert!(std::rc::Rc::ptr_eq(
            &first,
            &edit.row_view(0).expect("shared after Undo"),
        ));
        assert_eq!(edit.row_view(3).expect("new batch").values[0], int(4));
    }

    #[test]
    fn ineligible_rows_and_stale_pastes_never_stage_partial_changes() {
        let edit = edit();
        let mut incomplete = row(3, vec![int(3), text("不完整")]);
        incomplete.values[0].truncated = true;
        edit.store.append([incomplete]);
        assert!(!edit.can_edit_row(2));
        assert!(edit.delete(&[0, 2]).is_err());
        assert_eq!(edit.dirty_rows(), 0);
        assert!(
            edit.validate_cells([(0, 1, Some("王五")), (2, 1, Some("不合法"))])
                .is_err()
        );
        assert_eq!(edit.dirty_rows(), 0);
        let validated = edit
            .validate_cells([(0, 1, Some("王五"))])
            .expect("candidate");
        edit.set_text(1, 1, "其他改动").expect("other");
        assert!(edit.stage_cells(validated).is_err());
        assert_eq!(edit.row_view(0).expect("unchanged").values[1], text("张三"));
    }

    #[test]
    fn mixed_settlement_maps_result_indices_and_retires_only_committed_history() {
        use crate::proto::services::v1::{ChangeOutcome, RowChangeResult};

        let edit = edit();
        edit.delete(&[0]).expect("earlier row");
        edit.set_text(1, 1, "孙六").expect("later row");
        let (batch, _) = edit.batch().expect("freeze");
        assert_eq!(batch.targets[0].row, 1, "updates precede deletes");
        assert_eq!(batch.targets[1].row, 0);
        let failed = edit.apply_results(
            &batch,
            &[
                RowChangeResult {
                    change_index: 0,
                    outcome: ChangeOutcome::Applied as i32,
                    rows_affected: 1,
                    ..Default::default()
                },
                RowChangeResult {
                    change_index: 1,
                    outcome: ChangeOutcome::Conflict as i32,
                    ..Default::default()
                },
            ],
        );
        assert_eq!(failed.len(), 1);
        assert_eq!(
            edit.store.row_at(1).expect("new baseline").values[1],
            text("孙六")
        );
        assert_eq!(edit.undo(), [0]);
        assert_eq!(
            edit.store.row_at(1).expect("new baseline").values[1],
            text("孙六")
        );
        assert!(!edit.undo_available());
    }

    #[test]
    fn edit_then_delete_produces_one_update_and_one_delete() {
        let edit = edit();
        edit.set_text(0, 1, "王五").expect("改值");
        edit.set_text(0, 0, "9").expect("改主键");
        edit.delete(&[1]).expect("标删");
        assert_eq!(edit.dirty_rows(), 2);
        let (batch, insert) = edit.batch().expect("构建批次");
        assert!(insert.is_none());
        assert_eq!(batch.updates.len(), 1);
        assert_eq!(batch.deletes.len(), 1);
        // 定位用的是**原始**主键值，不是改后值。
        let key = batch.updates[0].key.as_ref().expect("有主键");
        assert_eq!(key.values.len(), 1);
        assert_eq!(key.values[0].column, "id");
        assert_eq!(key.values[0].value.as_ref(), Some(&int(1)));
    }

    #[test]
    fn discard_clears_everything() {
        let edit = edit();
        edit.set_text(0, 1, "王五").expect("改值");
        edit.delete(&[1]).expect("标删");
        edit.discard();
        assert_eq!(edit.dirty_rows(), 0);
        let (batch, _) = edit.batch().expect("构建批次");
        assert!(batch.is_empty());
    }

    #[test]
    fn insert_draft_only_carries_the_columns_that_were_filled() {
        let edit = edit();
        assert!(edit.can_insert());
        edit.begin_insert().expect("开始新行");
        assert!(edit.has_insert());
        edit.set_insert_text(1, "新行").expect("填值");
        let (batch, insert) = edit.batch().expect("构建批次");
        assert!(batch.is_empty());
        let insert = insert.expect("有新行");
        assert_eq!(insert.values.len(), 1, "只带填过的列");
    }

    #[test]
    fn composite_key_compares_every_original_value_in_projection_order() {
        let store = crate::results::RowStore::default();
        store.append([row(1, vec![int(12), text("原值"), int(45)])]);
        let edit = ResultEdit::build(
            object(),
            vec![
                column("part_b", 0, true),
                column("name", 1, false),
                column("part_a", 2, true),
            ],
            vec!["part_a".to_owned(), "part_b".to_owned()],
            store,
        );
        assert!(edit.can_edit_row(0));
        assert!(!edit.can_delete_row(0), "partial projection cannot delete");
        edit.set_text(0, 2, "21").expect("stage key update");
        let (batch, _) = edit.batch().expect("freeze");
        let update = &batch.updates[0];
        let original = update.key.as_ref().expect("key");
        assert_eq!(original.values[0].column, "part_a");
        assert_eq!(original.values[0].value, Some(int(45)));
        assert_eq!(original.values[1].column, "part_b");
        assert_eq!(original.values[1].value, Some(int(12)));
        assert_eq!(update.changes[0].value, Some(int(21)));
        assert_eq!(update.original_values[1].column, "name");
        assert_eq!(update.original_values[1].value, Some(text("原值")));
    }

    #[test]
    fn undo_restores_insert_value_modes_and_row_identity() {
        let edit = edit();
        edit.begin_insert().expect("add");
        let id = edit.insert_id();
        assert!(edit.insert_initial(1).expect("default").is_omit);
        edit.set_insert_text(1, "").expect("empty text");
        let empty = edit.insert_initial(1).expect("empty");
        assert!(!empty.is_omit && !empty.is_null && empty.text.is_empty());
        edit.set_insert_null(1).expect("null");
        assert!(edit.insert_initial(1).expect("null").is_null);
        edit.set_insert_omit(1).expect("omit");
        assert!(edit.insert_initial(1).expect("default").is_omit);
        edit.undo();
        assert!(edit.insert_initial(1).expect("null again").is_null);
        edit.revert_insert().expect("remove local row");
        assert!(!edit.has_insert());
        edit.undo();
        assert_eq!(edit.insert_id(), id);
        edit.undo();
        edit.undo();
        edit.undo();
        assert!(!edit.has_insert());
        edit.begin_insert().expect("new insert");
        assert_ne!(edit.insert_id(), id);
    }

    #[test]
    fn undo_evicts_old_operations_without_losing_current_draft() {
        let edit = edit();
        for operation in 1..=103 {
            edit.set_text(0, 1, &format!("change-{operation}"))
                .expect("stage");
        }
        assert!(edit.take_history_evicted());
        assert_eq!(
            edit.row_view(0).expect("current").values[1],
            text("change-103")
        );
        for _ in 0..100 {
            assert_eq!(edit.undo(), [0]);
        }
        assert_eq!(edit.undo(), Vec::<usize>::new());
        assert_eq!(
            edit.row_view(0).expect("remaining draft").values[1],
            text("change-3")
        );
        assert_eq!(edit.dirty_rows(), 1);
    }

    #[test]
    fn incremental_memory_retains_only_changed_fields_and_releases_old_rows() {
        let rss = || {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|status| {
                    status
                        .lines()
                        .find(|line| line.starts_with("VmRSS:"))
                        .map(str::to_owned)
                })
        };
        let rss_before = rss();
        let store = crate::results::RowStore::default();
        let payload = "x".repeat(256);
        store.append(
            (1..=25_000).map(|number| row(number, vec![int(number as i64), text(&payload)])),
        );
        let shared = store.row_at(0).expect("original");
        let weak = std::rc::Rc::downgrade(&shared);
        let rss_loaded = rss();
        let edit = build(store);
        assert_eq!(std::rc::Rc::strong_count(&shared), 2);
        assert!(edit.rows.borrow().is_empty());
        let rss_eligible = rss();
        for index in 0..8 {
            edit.set_text(index, 1, "changed").expect("stage");
        }
        let rss_edited = rss();
        edit.store.append(
            (25_001..=30_000).map(|number| row(number, vec![int(number as i64), text(&payload)])),
        );
        assert_eq!(edit.store.rows_len(), 30_000);
        assert_eq!(edit.rows.borrow().len(), 8);
        assert_eq!(
            edit.rows
                .borrow()
                .values()
                .map(|draft| draft.changes.len())
                .sum::<usize>(),
            8
        );
        assert!(std::rc::Rc::ptr_eq(
            &shared,
            &edit.store.row_at(0).expect("unchanged raw")
        ));
        assert_eq!(std::rc::Rc::strong_count(&shared), 3);
        let rss_appended = rss();
        drop(shared);
        drop(edit);
        assert!(weak.upgrade().is_none());
        eprintln!(
            "query draft memory rows=25000->30000 changed_rows=8 changed_fields=8 rss_before={rss_before:?} rss_loaded={rss_loaded:?} rss_eligible={rss_eligible:?} rss_edited={rss_edited:?} rss_appended={rss_appended:?} rss_drop={:?}",
            rss()
        );
    }
}
