//! Bounded local Undo journal shared by query and table grids.

use super::{InsertDraft, InsertMode};
use crate::l10n;
use crate::proto::common::v1::ColumnValue;
use prost::Message;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

const WORKSPACE_OPERATIONS: usize = 100;
pub(crate) const WORKSPACE_BYTES: usize = 8 * 1024 * 1024;
const GLOBAL_BYTES: usize = 32 * 1024 * 1024;

/// A local row incarnation within one workspace. IDs may be reused by a
/// different workspace, but are never reassigned to another row in this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RowId(pub(crate) u64);

#[derive(Debug)]
pub(crate) enum Delta {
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
    pub(crate) fn row(&self) -> RowId {
        match self {
            Self::Cell { row, .. }
            | Self::Deleted { row, .. }
            | Self::Added { row }
            | Self::InsertMode { row, .. }
            | Self::RemovedInsert { row, .. } => *row,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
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

pub(crate) struct Operation {
    workspace: u64,
    pub(crate) changes: Vec<Delta>,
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

pub(crate) struct History {
    pub(crate) workspace: u64,
    pub(crate) revision: Cell<u64>,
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

    pub(crate) fn clear(&self) {
        self.bump();
        JOURNAL.with(|journal| self.invalidate(journal, |_| true));
    }

    pub(crate) fn forget_rows(&self, rows: &BTreeSet<RowId>) {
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

    pub(crate) fn check_undo_size(bytes: usize) -> Result<(), String> {
        if bytes.saturating_add(std::mem::size_of::<Operation>()) > WORKSPACE_BYTES {
            return Err(l10n::t("data_page.undo_too_large").to_owned());
        }
        Ok(())
    }

    fn cost(changes: &[Delta]) -> usize {
        std::mem::size_of::<Operation>() + changes.iter().map(Delta::bytes).sum::<usize>()
    }

    pub(crate) fn record(&self, changes: Vec<Delta>) -> bool {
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

    pub(crate) fn pop(&self) -> Option<Operation> {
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

    pub(crate) fn available(&self) -> bool {
        JOURNAL.with(|journal| {
            journal
                .borrow()
                .entries
                .iter()
                .any(|entry| entry.workspace == self.workspace)
        })
    }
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
