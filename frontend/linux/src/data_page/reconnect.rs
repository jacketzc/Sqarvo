use gtk::prelude::WidgetExt;

use super::{DataPage, DataState, TableDraft, TableEntry, TableFailure, TableOpen, l10n};
use crate::backend::table::BrowseQuery;
use std::rc::Rc;

impl DataPage {
    pub(crate) fn is_disconnected(&self) -> bool {
        self.state.get() == DataState::Disconnected
    }

    pub(crate) fn describe_profile_disconnect(&self, reason: &str) {
        self.recovery.set_visible(false);
        self.set_status(reason, "warning");
    }

    /// Retain the previous grid while a new session reads the same object and page.
    pub(crate) fn begin_reconnect(&self, session_id: &str) -> Option<(TableEntry, BrowseQuery)> {
        let table = {
            let mut table = self.table.borrow_mut();
            let table = table.as_mut()?;
            table.reference.session_id = session_id.to_owned();
            table.clone()
        };
        let pager = self.pager.get();
        let query = BrowseQuery {
            offset: pager.offset,
            page_size: pager.page_size,
            spec: self.applied_browse.borrow().clone(),
            include_total: true,
        };
        self.reconnecting.set(true);
        self.permission_denied.set(false);
        self.recovery.set_visible(false);
        self.errors_scroll.set_visible(false);
        self.set_state(DataState::Loading);
        self.set_loading_page(true);
        self.set_status(l10n::t("data_page.browse_pending"), "normal");
        Some((table, query))
    }

    pub(super) fn finish_reconnect(self: &Rc<Self>, open: TableOpen) {
        self.reconnecting.set(false);
        let has_draft = self.pending_change_count() > 0 || self.has_active_edit();
        if !has_draft {
            self.clear_reconnect_guards();
            self.show_open(open);
            return;
        }

        let same_object = self.table_reference().as_ref() == Some(&open.table.reference);
        let same_page = open.offset == self.pager.get().offset;
        let baseline_confirmed = same_object
            && same_page
            && !self.structure_stale.get()
            && !self.has_active_edit()
            && !self.write_outcome_unknown.get()
            && !self.transaction_unconfirmed.get()
            && self.draft.borrow().as_ref().is_some_and(|draft| {
                let fresh =
                    TableDraft::new(open.columns.clone(), open.primary_key(), &open.rows, None);
                !open.read_only
                    && !open
                        .rows
                        .iter()
                        .flat_map(|row| &row.cells)
                        .any(|cell| cell.truncated)
                    && draft.matches_reconnect_baseline(&fresh)
            });
        if baseline_confirmed {
            // The row IDs still address the same values and PKs. Keep the local edits
            // and bind future actions to the freshly opened table and transaction state.
            self.table.replace(Some(open.table));
            self.clear_reconnect_guards();
            self.read_failed.set(false);
            let total =
                super::TotalInfo::from_proto(open.total_kind, open.total_rows, open.total_skipped);
            self.has_more.set(open.has_more);
            self.pager.set(super::PagerState::new(
                open.offset,
                open.page_size,
                total,
                open.has_more,
                open.rows.len() as u64,
            ));
            self.set_loading_page(false);
            self.set_state(if open.rows.is_empty() {
                DataState::Empty
            } else {
                DataState::Ready
            });
            self.set_status(l10n::t("data_page.reconnect_draft_confirmed"), "normal");
            self.update_dirty_label();
            self.update_buttons();
        } else {
            self.freeze_reconnect(l10n::t("data_page.reconnect_draft_frozen"));
        }
    }

    pub(super) fn fail_reconnect(&self, failure: &TableFailure) {
        self.reconnecting.set(false);
        self.freeze_reconnect(&failure.message());
    }

    fn freeze_reconnect(&self, message: &str) {
        self.reconnect_frozen.set(true);
        self.read_failed.set(true);
        self.set_loading_page(false);
        self.set_state(DataState::Error);
        let mut messages = vec![message];
        if self.write_outcome_unknown.get() {
            messages.push(l10n::t("data_page.edit_result_unknown"));
        }
        if self.transaction_unconfirmed.get() {
            messages.push(l10n::t("data_page.txn_unconfirmed"));
        }
        self.set_status(&messages.join(" "), "warning");
        self.update_dirty_label();
        self.update_buttons();
    }

    fn clear_reconnect_guards(&self) {
        self.reconnect_frozen.set(false);
        self.structure_stale.set(false);
        self.structure_missing.set(false);
        self.write_outcome_unknown.set(false);
        self.transaction_unconfirmed.set(false);
        self.badge.borrow_mut().restore(None, false, false);
        self.sync_badge();
    }
}
