//! Bounded application-wide storage for per-workspace local Undo.

use super::{DataPage, EditTarget, InsertDraft, InsertMode, RowId, TableDraft, l10n};
use crate::proto::common::v1::ColumnValue;
use crate::table_data::{null_value, parse_cell_input, same_value};
use gtk::prelude::*;
use prost::Message;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

const WORKSPACE_OPERATIONS: usize = 100;
const WORKSPACE_BYTES: usize = 8 * 1024 * 1024;
const GLOBAL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug)]
pub(super) enum Delta {
    Cell {
        row: RowId,
        column: usize,
        before: ColumnValue,
        after_bytes: usize,
    },
    Deleted {
        row: RowId,
        before: bool,
    },
    Added {
        row: RowId,
    },
    InsertMode {
        row: RowId,
        column: usize,
        before: InsertMode,
        after_bytes: usize,
    },
    RemovedInsert {
        row: RowId,
        before: Box<InsertDraft>,
    },
}

impl Delta {
    fn row(&self) -> RowId {
        match self {
            Self::Cell { row, .. }
            | Self::Deleted { row, .. }
            | Self::Added { row }
            | Self::InsertMode { row, .. }
            | Self::RemovedInsert { row, .. } => *row,
        }
    }

    fn bytes(&self) -> usize {
        let payload = match self {
            Self::Cell {
                before,
                after_bytes,
                ..
            } => before.encoded_len() + after_bytes,
            Self::InsertMode {
                before,
                after_bytes,
                ..
            } => {
                let before_bytes = match before {
                    InsertMode::Text(text) => text.capacity(),
                    _ => 0,
                };
                before_bytes + after_bytes
            }
            Self::RemovedInsert { before, .. } => before.undo_bytes(),
            _ => 0,
        };
        std::mem::size_of::<Self>() + payload
    }
}

struct Operation {
    workspace: u64,
    changes: Vec<Delta>,
    bytes: usize,
}

#[derive(Default)]
struct Journal {
    entries: VecDeque<Operation>,
    bytes: usize,
}

impl Journal {
    fn remove(&mut self, index: usize) -> Option<Operation> {
        let entry = self.entries.remove(index)?;
        self.bytes -= entry.bytes;
        Some(entry)
    }

    fn push(&mut self, operation: Operation) -> bool {
        let workspace = operation.workspace;
        let newest_bytes = operation.bytes;
        let mut entries = self
            .entries
            .iter()
            .filter(|entry| entry.workspace == workspace)
            .fold((0, 0), |(count, bytes), entry| {
                (count + 1, bytes + entry.bytes)
            });
        let mut evicted = false;
        while entries.0 >= WORKSPACE_OPERATIONS || entries.1 + newest_bytes > WORKSPACE_BYTES {
            let index = self
                .entries
                .iter()
                .position(|entry| entry.workspace == workspace)
                .expect("workspace accounting includes an older operation");
            let removed = self.remove(index).expect("workspace entry exists");
            entries.0 -= 1;
            entries.1 -= removed.bytes;
            evicted = true;
        }
        while self.bytes + newest_bytes > GLOBAL_BYTES {
            self.remove(0);
            evicted = true;
        }
        self.bytes += newest_bytes;
        self.entries.push_back(operation);
        evicted
    }
}

thread_local! {
    static JOURNAL: RefCell<Journal> = RefCell::new(Journal::default());
}
static NEXT_HISTORY: AtomicU64 = AtomicU64::new(1);

pub(super) struct History {
    workspace: u64,
    pub(super) revision: Cell<u64>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            workspace: NEXT_HISTORY.fetch_add(1, Ordering::Relaxed),
            revision: Cell::new(0),
        }
    }
}

impl Drop for History {
    fn drop(&mut self) {
        let _ = JOURNAL.try_with(|journal| self.invalidate(journal, |_| true));
    }
}

impl History {
    fn invalidate(&self, journal: &RefCell<Journal>, discard: impl Fn(&Operation) -> bool) {
        let mut journal = journal.borrow_mut();
        journal
            .entries
            .retain(|entry| entry.workspace != self.workspace || !discard(entry));
        journal.bytes = journal.entries.iter().map(|entry| entry.bytes).sum();
    }

    fn bump(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    pub(super) fn clear(&self) {
        self.bump();
        JOURNAL.with(|journal| self.invalidate(journal, |_| true));
    }

    pub(super) fn forget_rows(&self, rows: &BTreeSet<RowId>) {
        if rows.is_empty() {
            return;
        }
        self.bump();
        JOURNAL.with(|journal| {
            let mut journal = journal.borrow_mut();
            journal.entries.retain_mut(|entry| {
                if entry.workspace == self.workspace {
                    entry.changes.retain(|delta| !rows.contains(&delta.row()));
                    entry.changes.shrink_to_fit();
                    entry.bytes = Self::cost(&entry.changes);
                }
                !entry.changes.is_empty()
            });
            journal.bytes = journal.entries.iter().map(|entry| entry.bytes).sum();
        });
    }

    pub(super) fn check_undo_size(bytes: usize) -> Result<(), String> {
        if bytes.saturating_add(std::mem::size_of::<Operation>()) > WORKSPACE_BYTES {
            return Err(l10n::t("data_page.undo_too_large").to_owned());
        }
        Ok(())
    }

    fn cost(changes: &[Delta]) -> usize {
        std::mem::size_of::<Operation>() + changes.iter().map(Delta::bytes).sum::<usize>()
    }

    pub(super) fn record(&self, changes: Vec<Delta>) -> bool {
        if changes.is_empty() {
            return false;
        }
        self.bump();
        let bytes = Self::cost(&changes);
        if bytes > WORKSPACE_BYTES {
            JOURNAL.with(|journal| self.invalidate(journal, |_| true));
            return true;
        }
        let mut changes = changes;
        changes.shrink_to_fit();
        JOURNAL.with(|journal| {
            journal.borrow_mut().push(Operation {
                workspace: self.workspace,
                changes,
                bytes,
            })
        })
    }

    fn pop(&self) -> Option<Operation> {
        JOURNAL.with(|journal| {
            let mut journal = journal.borrow_mut();
            let index = journal
                .entries
                .iter()
                .rposition(|entry| entry.workspace == self.workspace)?;
            let operation = journal.remove(index)?;
            self.bump();
            Some(operation)
        })
    }

    fn available(&self) -> bool {
        JOURNAL.with(|journal| {
            journal
                .borrow()
                .entries
                .iter()
                .any(|entry| entry.workspace == self.workspace)
        })
    }
}

/// Candidate whose logical target was captured before any asynchronous read
/// or user confirmation. None means explicit SQL NULL.
#[derive(Clone, Copy)]
pub(super) struct CandidateTarget {
    identity: EditTarget,
    revision: u64,
}

pub(super) struct CellCandidate<'a> {
    pub(super) target: CandidateTarget,
    pub(super) text: Option<&'a str>,
}

struct ValidatedCell {
    target: EditTarget,
    before: ColumnValue,
    value: ColumnValue,
}

/// A local preview is bound to its workspace, page, visibility and draft revision.
pub(super) struct ValidatedCells {
    workspace: u64,
    revision: u64,
    cells: Vec<ValidatedCell>,
}

impl ValidatedCells {
    /// Raw typed before/after values for a preview, without write access to its receipt.
    pub(super) fn preview(&self) -> impl Iterator<Item = (EditTarget, &ColumnValue, &ColumnValue)> {
        self.cells
            .iter()
            .map(|cell| (cell.target, &cell.before, &cell.value))
    }
}

impl DataPage {
    pub(super) fn record_delta(&self, changes: Vec<Delta>) {
        if self.history.record(changes) {
            self.show_notice(l10n::t("data_page.undo_limit"));
        }
    }

    /// Capture a target before reading input asynchronously so a draft change
    /// in the meantime also invalidates its mapping.
    pub(super) fn capture_candidate_target(
        &self,
        row: usize,
        column: usize,
    ) -> Option<CandidateTarget> {
        Some(CandidateTarget {
            identity: self.capture_edit_target(row, column)?,
            revision: self.history.revision.get(),
        })
    }

    /// S14: validate all stable targets before showing a preview. Capture each
    /// index pairing via DataPage::capture_candidate_target in current visible order.
    /// No local or server state is changed.
    pub(super) fn validate_cell_candidates<'a>(
        &self,
        candidates: impl IntoIterator<Item = CellCandidate<'a>>,
    ) -> Result<ValidatedCells, String> {
        self.validate_candidates(candidates, true)
    }

    fn validate_candidates<'a>(
        &self,
        candidates: impl IntoIterator<Item = CellCandidate<'a>>,
        visible_only: bool,
    ) -> Result<ValidatedCells, String> {
        let mut cells = Vec::new();
        let mut seen = BTreeSet::new();
        let mut bytes = 0usize;
        for CellCandidate { target, text } in candidates {
            if target.revision != self.history.revision.get() {
                return Err(stale());
            }
            let target = target.identity;
            let (row, column) =
                self.resolve_for_staging(target, !visible_only)
                    .map_err(|error| {
                        if visible_only && let Some((row, column)) = self.candidate_position(target)
                        {
                            return self.cell_candidate_error(row, column, error);
                        }
                        error
                    })?;
            let checked = (|| {
                if !seen.insert((row, column))
                    || visible_only && (self.has_active_edit() || !self.column_is_visible(column))
                {
                    return Err(l10n::t("data_page.stale_edit_target").to_owned());
                }
                let draft = self.draft.borrow();
                let draft = draft.as_ref().ok_or_else(stale)?;
                let spec = draft.columns().get(column).ok_or_else(stale)?;
                let before = draft
                    .rows()
                    .get(row)
                    .and_then(|row| row.current.get(column))
                    .ok_or_else(stale)?;
                if text.is_some_and(|text| text.len() > WORKSPACE_BYTES.saturating_sub(bytes)) {
                    return Err(l10n::t("data_page.undo_too_large").to_owned());
                }
                let value = match text {
                    Some(text)
                        if before.kind != crate::proto::common::v1::ValueKind::Null as i32
                            && text == crate::table_data::edit_text(before) =>
                    {
                        before.clone()
                    }
                    Some(text) => parse_cell_input(text, spec)?,
                    None => null_value(),
                };
                draft.validate_cell(row, column, &value)?;
                if visible_only
                    && text.is_some()
                    && value.kind == crate::proto::common::v1::ValueKind::Null as i32
                {
                    return Err(l10n::t("data_page.explicit_null_required").to_owned());
                }
                bytes = bytes.saturating_add(
                    std::mem::size_of::<ValidatedCell>()
                        + value.encoded_len()
                        + before.encoded_len()
                        + std::mem::size_of::<Delta>(),
                );
                if bytes > WORKSPACE_BYTES {
                    return Err(l10n::t("data_page.undo_too_large").to_owned());
                }
                Ok(ValidatedCell {
                    target,
                    before: before.clone(),
                    value,
                })
            })();
            match checked {
                Ok(cell) => cells.push(cell),
                Err(error) if visible_only => {
                    return Err(self.cell_candidate_error(row, column, error));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(ValidatedCells {
            workspace: self.history.workspace,
            revision: self.history.revision.get(),
            cells,
        })
    }

    /// S14: revalidate the preview and stage all its changes as one local operation.
    /// Every fallible check precedes the first mutation. No RPC is sent.
    pub(super) fn apply_cell_candidates(&self, validated: ValidatedCells) -> Result<(), String> {
        if self.has_active_edit() {
            return Err(stale());
        }
        let rows = self.stage_candidates(validated, false)?;
        self.publish_local_rows(rows);
        Ok(())
    }

    fn stage_candidates(
        &self,
        validated: ValidatedCells,
        active: bool,
    ) -> Result<BTreeSet<usize>, String> {
        if validated.workspace != self.history.workspace
            || validated.revision != self.history.revision.get()
        {
            return Err(stale());
        }
        let resolved = validated
            .preview()
            .map(|(target, _, _)| self.resolve_for_staging(target, active))
            .collect::<Result<Vec<_>, _>>()?;
        let mut rows = BTreeSet::new();
        let mut changes = Vec::new();
        {
            let mut draft = self.draft.borrow_mut();
            let draft = draft.as_mut().ok_or_else(stale)?;
            for ((row, column), cell) in resolved.iter().copied().zip(&validated.cells) {
                draft.validate_cell(row, column, &cell.value)?;
                if !same_value(&cell.before, &draft.rows()[row].current[column]) {
                    return Err(stale());
                }
            }
            for ((row, column), cell) in resolved.into_iter().zip(validated.cells) {
                if same_value(&cell.before, &cell.value) {
                    continue;
                }
                let value = cell.value;
                let id = self
                    .grid_row_id(row)
                    .expect("validated row has an identity");
                let after_bytes = value.encoded_len();
                let before = draft.replace_cell(row, column, value);
                changes.push(Delta::Cell {
                    row: id,
                    column,
                    before,
                    after_bytes,
                });
                rows.insert(row);
            }
        }
        self.record_delta(changes);
        Ok(rows)
    }

    fn resolve_for_staging(
        &self,
        target: EditTarget,
        use_active: bool,
    ) -> Result<(usize, usize), String> {
        if use_active && self.inline_target() == Some(target) {
            self.resolve_inline_target(target)
        } else if use_active && self.full_edit_matches(target) {
            self.resolve_full_target(target)
        } else {
            self.resolve_edit_target(target)
        }
    }

    pub(super) fn stage_cell_text(
        &self,
        row: usize,
        column: usize,
        text: &str,
    ) -> Result<(), String> {
        self.stage_cell(row, column, Some(text))
    }

    pub(super) fn stage_cell(
        &self,
        row: usize,
        column: usize,
        text: Option<&str>,
    ) -> Result<(), String> {
        let target = self
            .capture_candidate_target(row, column)
            .ok_or_else(stale)?;
        let candidates = [CellCandidate { target, text }];
        // The table preview path also handles synchronous one-cell edits in the grid.
        if !self.has_active_edit() && self.column_is_visible(column) && self.root.is_mapped() {
            let validated = self.validate_cell_candidates(candidates)?;
            return self.apply_cell_candidates(validated);
        }
        let validated = self.validate_candidates(candidates, false)?;
        self.stage_candidates(validated, true)?;
        Ok(())
    }

    pub(super) fn publish_local_rows(&self, rows: BTreeSet<usize>) {
        for row in rows {
            self.refresh_row(row);
        }
        self.sync_selection_detail();
        self.errors_scroll.set_visible(false);
        self.update_dirty_label();
        self.update_buttons();
    }

    pub(super) fn undo_available(&self) -> bool {
        !self.has_active_edit()
            && !self.operation_in_flight()
            && !self.is_read_only()
            && self.history.available()
    }

    pub(super) fn undo_local(&self) {
        if !self.undo_available() {
            return;
        }
        let Some(operation) = self.history.pop() else {
            return;
        };
        let mut rows = BTreeSet::new();
        for change in operation.changes.into_iter().rev() {
            if let Delta::RemovedInsert { row, before } = change {
                self.restore_insert(row, *before);
                continue;
            }
            let Some(index) = self.resolve_detail_row(change.row()) else {
                // Page replacements and server results retire affected operations.
                debug_assert!(false, "Undo target left the workspace");
                self.history.clear();
                break;
            };
            match change {
                Delta::Added { .. } => self.clear_insert(),
                Delta::InsertMode { column, before, .. } => {
                    if let Some(insert) = self.insert.borrow_mut().as_mut() {
                        insert.replace_mode(column, before);
                    }
                    self.refresh_insert_row();
                }
                Delta::Cell { column, before, .. } => {
                    if let Some(draft) = self.draft.borrow_mut().as_mut() {
                        draft.replace_cell(index, column, before);
                        rows.insert(index);
                    }
                }
                Delta::Deleted { before, .. } => {
                    if let Some(draft) = self.draft.borrow_mut().as_mut() {
                        draft.replace_deleted(index, before);
                        rows.insert(index);
                    }
                }
                Delta::RemovedInsert { .. } => unreachable!(),
            }
        }
        self.publish_local_rows(rows);
    }

    pub(super) fn revert_cell(&self, row: usize, column: usize) {
        if self.guard_active_edit() || self.edit_block_reason(row, column).is_some() {
            return;
        }
        let Some(id) = self.grid_row_id(row) else {
            return;
        };
        if self.insert_index() == Some(row) {
            let changed = self.insert.borrow_mut().as_mut().and_then(|insert| {
                let current = &insert.cells().get(column)?.mode;
                (*current != InsertMode::Omit)
                    .then(|| insert.replace_mode(column, InsertMode::Omit))
            });
            if let Some(before) = changed {
                self.record_delta(vec![Delta::InsertMode {
                    row: id,
                    column,
                    before,
                    after_bytes: 0,
                }]);
                self.refresh_insert_row();
            }
            self.publish_local_rows(BTreeSet::new());
            return;
        }
        let changes = {
            let mut draft = self.draft.borrow_mut();
            let Some(draft) = draft.as_mut() else { return };
            Self::revert_columns(draft, row, id, [column])
        };
        match changes {
            Ok(changes) => {
                self.record_delta(changes);
                self.publish_local_rows(BTreeSet::from([row]));
            }
            Err(reason) => self.set_status(&reason, "warning"),
        }
    }

    fn revert_columns(
        draft: &mut TableDraft,
        index: usize,
        row: RowId,
        columns: impl IntoIterator<Item = usize>,
    ) -> Result<Vec<Delta>, String> {
        let current = &draft.rows()[index];
        let fields = columns
            .into_iter()
            .filter(|&column| current.dirty.get(column).copied().unwrap_or(false))
            .collect::<Vec<_>>();
        let bytes = 2 * std::mem::size_of::<Delta>()
            + fields
                .iter()
                .map(|&field| {
                    std::mem::size_of::<Delta>()
                        + current.original[field].encoded_len()
                        + current.current[field].encoded_len()
                })
                .sum::<usize>();
        History::check_undo_size(bytes)?;
        Ok(Self::replace_reverted_columns(draft, index, row, fields))
    }

    fn replace_reverted_columns(
        draft: &mut TableDraft,
        index: usize,
        row: RowId,
        columns: impl IntoIterator<Item = usize>,
    ) -> Vec<Delta> {
        let mut changes = Vec::new();
        for column in columns {
            if draft.rows()[index].dirty[column] {
                let original = draft.rows()[index].original[column].clone();
                let after_bytes = original.encoded_len();
                let before = draft.replace_cell(index, column, original);
                changes.push(Delta::Cell {
                    row,
                    column,
                    before,
                    after_bytes,
                });
            }
        }
        changes
    }

    #[cfg(test)]
    pub(super) fn revert_row(&self, index: usize) {
        self.revert_rows(&[index]);
    }

    pub(super) fn can_revert_rows(&self, indices: &[usize]) -> bool {
        if self.has_active_edit() || self.is_read_only() || self.operation_in_flight() {
            return false;
        }
        let draft = self.draft.borrow();
        indices.iter().any(|&index| {
            self.insert_index() == Some(index)
                || draft
                    .as_ref()
                    .and_then(|draft| draft.rows().get(index))
                    .is_some_and(|row| row.is_dirty())
                    && self.row_is_deletable(index)
        })
    }

    pub(super) fn revert_rows(&self, indices: &[usize]) {
        if !self.can_revert_rows(indices) {
            return;
        }
        let loaded: Vec<_> = indices
            .iter()
            .copied()
            .filter(|&index| self.row_is_deletable(index))
            .filter_map(|index| Some((index, self.grid_row_id(index)?)))
            .collect();
        let insert_row = self
            .insert_index()
            .filter(|index| indices.contains(index))
            .and_then(|index| self.grid_row_id(index));
        let mut draft_guard = self.draft.borrow_mut();
        let Some(draft) = draft_guard.as_mut() else {
            return;
        };
        let delta_size = std::mem::size_of::<Delta>();
        let mut bytes = insert_row.map_or(0, |_| {
            delta_size
                + self
                    .insert
                    .borrow()
                    .as_ref()
                    .map_or(0, InsertDraft::undo_bytes)
        });
        for &(index, _) in &loaded {
            let row = &draft.rows()[index];
            if row.deleted {
                bytes = bytes.saturating_add(delta_size);
            }
            for (column, &dirty) in row.dirty.iter().enumerate() {
                if dirty {
                    bytes = bytes.saturating_add(
                        delta_size
                            + row.original[column].encoded_len()
                            + row.current[column].encoded_len(),
                    );
                }
            }
        }
        if let Err(reason) = History::check_undo_size(bytes.saturating_add(2 * delta_size)) {
            drop(draft_guard);
            self.set_status(&reason, "warning");
            return;
        }
        // The budget check covers all selected rows before any local mutation.
        let mut changes = Vec::new();
        let mut refreshed = BTreeSet::new();
        for (index, row) in loaded {
            let fields = draft.rows()[index].dirty.len();
            changes.extend(Self::replace_reverted_columns(draft, index, row, 0..fields));
            if draft.replace_deleted(index, false) {
                changes.push(Delta::Deleted { row, before: true });
            }
            refreshed.insert(index);
        }
        drop(draft_guard);
        if let Some(row) = insert_row {
            let insert = self.insert.borrow_mut().take();
            if let Some(before) = insert {
                self.drop_grid_draft();
                changes.push(Delta::RemovedInsert {
                    row,
                    before: Box::new(before),
                });
            }
        }
        self.record_delta(changes);
        self.publish_local_rows(refreshed);
    }
}

fn stale() -> String {
    l10n::t("data_page.stale_edit_target").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_evicts_oldest_at_each_bound() {
        let mut journal = Journal::default();
        let entry = |workspace, bytes| Operation {
            workspace,
            bytes,
            changes: Vec::new(),
        };
        for _ in 0..WORKSPACE_OPERATIONS {
            assert!(!journal.push(entry(1, 1)));
        }
        assert!(!journal.push(entry(2, 1)));
        assert!(journal.push(entry(1, 1)));
        assert_eq!(
            journal
                .entries
                .iter()
                .filter(|op| op.workspace == 1)
                .count(),
            100
        );
        assert_eq!(
            journal
                .entries
                .iter()
                .filter(|op| op.workspace == 2)
                .count(),
            1
        );
        assert!(journal.push(entry(1, WORKSPACE_BYTES)));
        assert_eq!(
            journal
                .entries
                .iter()
                .filter(|op| op.workspace == 1)
                .count(),
            1
        );
        for workspace in 2..=5 {
            journal.push(entry(workspace, WORKSPACE_BYTES));
        }
        assert_eq!(journal.bytes, GLOBAL_BYTES);
        assert_eq!(journal.entries.front().unwrap().workspace, 2);
    }
}
