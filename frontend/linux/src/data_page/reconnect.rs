use gtk::prelude::WidgetExt;

use super::{DataPage, DataState, TableEntry, TableFailure, TableOpen, l10n};
use crate::backend::table::BrowseQuery;
use std::rc::Rc;

impl DataPage {
    pub(crate) fn is_disconnected(&self) -> bool {
        self.state.get() == DataState::Disconnected
    }

    pub(crate) fn describe_profile_disconnect(&self, reason: &str) {
        self.recovery.set_visible(false);
        if self.transaction_unconfirmed.get() || self.previous_transaction_unconfirmed.get() {
            self.set_status(
                &format!("{reason} {}", l10n::t("data_page.previous_txn_unconfirmed")),
                "warning",
            );
        } else {
            self.set_status(reason, "warning");
        }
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
            if self.previous_transaction_unconfirmed.get() {
                self.set_status(l10n::t("data_page.previous_txn_unconfirmed"), "warning");
            }
            return;
        }

        // BrowseTable returns the requested qualified name, not a durable object identity.
        // SQLite and MariaDB provide no continuity proof through this contract.
        self.freeze_reconnect(l10n::t("data_page.reconnect_draft_frozen"));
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
        if self.transaction_unconfirmed.get() || self.previous_transaction_unconfirmed.get() {
            messages.push(l10n::t("data_page.previous_txn_unconfirmed"));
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
        // Successful recovery retires the old session's guard, while its outcome
        // remains visible for the lifetime of this tab.
        if self.transaction_unconfirmed.replace(false) {
            self.previous_transaction_unconfirmed.set(true);
        }
        self.badge.borrow_mut().restore(None, false, false);
        self.sync_badge();
    }
}
