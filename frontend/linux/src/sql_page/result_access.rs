//! Result identity and read-only access for consumers of the loaded SQL rows.

use std::rc::Rc;
use std::sync::Arc;

use crate::backend::execution::ExecutionSnapshot;
use crate::backend::query::RowView;
use crate::proto::services::v1::ObjectRef;
use crate::results::{RowStore, RunState};

/// A result belongs to one accepted run on one physical session generation.
#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "S23 uses the complete result identity before editing"
)]
pub(crate) struct ResultIdentity {
    pub(crate) run: Arc<ExecutionSnapshot>,
    pub(crate) query_id: String,
    pub(crate) statement_index: u32,
    pub(crate) result_ordinal: usize,
}

/// Read state and edit evidence have independent lifetimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResultReadState {
    Waiting,
    Fetching,
    Available,
    Complete,
    Discarded,
    Limited,
    Cancelling,
    Cancelled,
    Failed,
    Closing,
    Closed,
    Invalidated,
    Unconfirmed,
}

impl ResultReadState {
    pub(crate) fn from_grid(state: RunState, has_more: bool) -> Self {
        match state {
            RunState::Idle => Self::Waiting,
            RunState::Loading => Self::Fetching,
            RunState::Streaming if has_more => Self::Available,
            RunState::Complete | RunState::Empty | RunState::NoResultSet => Self::Complete,
            RunState::Limited => Self::Limited,
            RunState::Cancelling => Self::Cancelling,
            RunState::Cancelled => Self::Cancelled,
            RunState::Error => Self::Failed,
            RunState::Undelivered => Self::Closed,
            RunState::Disconnected => Self::Invalidated,
            RunState::Streaming | RunState::ExecuteUnconfirmed | RunState::CancelUnconfirmed => {
                Self::Unconfirmed
            }
        }
    }

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Waiting => "tabs.results_read_waiting",
            Self::Fetching => "tabs.results_read_fetching",
            Self::Available => "tabs.results_read_available",
            Self::Complete => "tabs.results_read_complete",
            Self::Discarded => "tabs.results_read_discarded",
            Self::Limited => "tabs.results_read_limited",
            Self::Cancelling => "tabs.query_state_cancelling",
            Self::Cancelled => "tabs.results_ph_cancelled_title",
            Self::Failed => "tabs.results_read_failed",
            Self::Closing => "tabs.results_read_closing",
            Self::Closed => "tabs.results_read_closed",
            Self::Invalidated => "data_page.txn_disconnected_label",
            Self::Unconfirmed => "tabs.results_read_unconfirmed",
        }
    }
}

/// Source columns and the complete original primary key verified by the server.
#[derive(Clone, Debug, Default)]
pub(crate) enum EditEvidence {
    #[default]
    Unverified,
    Unsupported,
    Verified {
        object: ObjectRef,
        key_columns: Vec<usize>,
    },
}

/// Shared loaded rows and a snapshot of their read/edit context.
/// A caller refreshes the context after lifecycle events and before writing.
#[derive(Clone)]
#[allow(
    dead_code,
    reason = "S23 consumes the loaded-row API; S22 keeps write entry points frozen"
)]
pub(crate) struct ResultAccess {
    pub(crate) identity: ResultIdentity,
    pub(crate) read: ResultReadState,
    pub(crate) edit: EditEvidence,
    pub(crate) cursor_open: bool,
    pub(crate) session_valid: bool,
    store: RowStore,
}

#[allow(
    dead_code,
    reason = "S23 uses the same row store and append signal as the grid"
)]
impl ResultAccess {
    pub(crate) fn new(
        identity: ResultIdentity,
        read: ResultReadState,
        edit: EditEvidence,
        cursor_open: bool,
        session_valid: bool,
        store: RowStore,
    ) -> Self {
        Self {
            identity,
            read,
            edit,
            cursor_open,
            session_valid,
            store,
        }
    }

    pub(crate) fn loaded_rows(&self) -> usize {
        self.store.rows_len()
    }

    pub(crate) fn row_at(&self, index: usize) -> Option<Rc<RowView>> {
        self.store.row_at(index)
    }

    pub(crate) fn observe_rows(
        &self,
        callback: impl Fn(u32, u32, u32) + 'static,
    ) -> gtk::glib::SignalHandlerId {
        use gtk::gio::prelude::ListModelExt;
        let mut_count = std::cell::Cell::new(self.store.rows_len());
        self.store.connect_items_changed(move |store, _, _, _| {
            let count = store.rows_len();
            let previous = mut_count.replace(count);
            if count > previous {
                callback(
                    u32::try_from(previous).unwrap_or(u32::MAX),
                    0,
                    u32::try_from(count - previous).unwrap_or(u32::MAX),
                );
            }
        })
    }

    pub(crate) fn disconnect_rows(&self, handler: gtk::glib::SignalHandlerId) {
        use gtk::glib::object::ObjectExt;
        self.store.disconnect(handler);
    }

    pub(crate) fn candidate_key(
        &self,
        row: usize,
    ) -> Option<Vec<crate::proto::common::v1::ColumnValue>> {
        let EditEvidence::Verified {
            key_columns,
            object,
        } = &self.edit
        else {
            return None;
        };
        if object.session_id != self.identity.run.session_id || !self.session_valid {
            return None;
        }
        let row = self.row_at(row)?;
        key_columns
            .iter()
            .map(|&column| {
                if row.cells.get(column)?.truncated {
                    return None;
                }
                let value = row.values.get(column)?;
                if value.value.is_none()
                    || value.truncated
                    || value.kind == crate::proto::common::v1::ValueKind::Null as i32
                {
                    return None;
                }
                Some(value.clone())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_and_edit_evidence_are_independent() {
        let store = RowStore::default();
        let evidence = EditEvidence::Verified {
            object: ObjectRef {
                name: "items".to_owned(),
                session_id: "session".to_owned(),
                ..ObjectRef::default()
            },
            key_columns: vec![0],
        };
        let identity = ResultIdentity {
            run: Arc::new(ExecutionSnapshot {
                structure_hints: Vec::new(),
                structure_owner: None,
                tab_id: "tab".to_owned(),
                session_id: "session".to_owned(),
                driver_id: "sqlite".to_owned(),
                ordinal: 7,
                actual_catalog: None,
                requested_catalog: None,
                script: None,
                sql: "SELECT id FROM items".to_owned(),
                range: 0..20,
                profile: sqarvo_sql_analysis::Profile::SQLite,
            }),
            query_id: "query".to_owned(),
            statement_index: 0,
            result_ordinal: 0,
        };
        let available = ResultAccess::new(
            identity.clone(),
            ResultReadState::Available,
            evidence.clone(),
            true,
            true,
            store.clone(),
        );
        let limited = ResultAccess::new(
            identity,
            ResultReadState::Limited,
            evidence,
            false,
            true,
            store.clone(),
        );
        assert!(matches!(available.edit, EditEvidence::Verified { .. }));
        assert!(matches!(limited.edit, EditEvidence::Verified { .. }));
        assert!(available.cursor_open && !limited.cursor_open);
        let changes = Rc::new(std::cell::Cell::new(None));
        let handler = available.observe_rows({
            let changes = changes.clone();
            move |position, removed, added| changes.set(Some((position, removed, added)))
        });
        let key = crate::proto::common::v1::ColumnValue {
            kind: crate::proto::common::v1::ValueKind::Int64 as i32,
            value: Some(crate::proto::common::v1::column_value::Value::Int64Value(
                42,
            )),
            ..Default::default()
        };
        store.append([RowView {
            number: 1,
            cells: vec![crate::backend::query::format_cell(&key)],
            values: vec![key.clone()],
        }]);
        assert_eq!(changes.get(), Some((0, 0, 1)));
        assert_eq!(available.candidate_key(0), Some(vec![key.clone()]));
        assert_eq!(limited.candidate_key(0), Some(vec![key]));
        assert_eq!(limited.loaded_rows(), 1);
        available.disconnect_rows(handler);
        assert_eq!(available.loaded_rows(), limited.loaded_rows());
    }
}
