use super::{TabHandle, TabSet};
use crate::browse::ConnectionState;
use crate::l10n;
use crate::proto::services::v1::ConnectionParams;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The profile parameters and latest browse session observed by a table tab.
pub(super) struct TableBinding {
    pub(super) params: ConnectionParams,
    pub(super) browse_session: RefCell<Option<String>>,
    pub(super) retry_on_activation: Cell<bool>,
}

impl TabSet {
    pub(crate) fn reconcile_table_connections(self: &Rc<Self>) {
        let Some(registry) = self.context.registry.as_ref() else {
            return;
        };
        for tab in self.tabs() {
            let Some(binding) = tab.table_binding.as_ref() else {
                continue;
            };
            let key = tab.bound_connection();
            let state = registry.snapshot(&key).map(|snapshot| snapshot.state);
            let live = registry.session_for_key(&key);
            let same_profile = registry.params_for_key(&key).as_ref() == Some(&binding.params);
            let disconnected = tab.data.as_ref().is_some_and(|data| data.is_disconnected());
            if live == *binding.browse_session.borrow()
                && (same_profile || disconnected || live.is_none())
            {
                continue;
            }
            if live.is_none()
                && matches!(
                    state,
                    Some(ConnectionState::Connecting | ConnectionState::DisconnectUnconfirmed)
                )
            {
                continue;
            }

            let was_live = binding.browse_session.replace(live.clone()).is_some();
            if was_live && !disconnected {
                let reason = l10n::t("data_page.reconnect_connection_closed");
                self.on_tab_lost(&tab.id, reason, false);
                if let Some(data) = tab.data.as_ref() {
                    data.describe_profile_disconnect(reason);
                }
            }
            tab.restore_after_close.set(live.is_some() && same_profile);
            if live.is_some()
                && !same_profile
                && let Some(data) = tab.data.as_ref()
            {
                let reason = l10n::t("data_page.reconnect_profile_changed");
                data.mark_disconnected(reason, false);
                data.describe_profile_disconnect(reason);
            }
        }
        self.resume_active_table();
    }

    pub(super) fn resume_active_table(self: &Rc<Self>) {
        if let Some(tab) = self.current() {
            self.resume_table(&tab, false);
        }
    }

    pub(super) fn resume_activated_table(self: &Rc<Self>) {
        if let Some(tab) = self.current() {
            self.resume_table(&tab, true);
        }
    }

    fn resume_table(self: &Rc<Self>, tab: &TabHandle, activated: bool) {
        let Some(binding) = tab.table_binding.as_ref() else {
            return;
        };
        let retry = activated && binding.retry_on_activation.get();
        if !self.backend_ready.get()
            || !(tab.restore_after_close.get() || retry)
            || self.session_slots.borrow().contains_key(&tab.id)
            || tab.session().is_some()
            || self.pending_close.borrow().as_ref() == Some(&tab.page)
        {
            return;
        }
        let Some(registry) = self.context.registry.as_ref() else {
            return;
        };
        let key = tab.bound_connection();
        if registry.session_for_key(&key).is_none()
            || registry.params_for_key(&key).as_ref() != Some(&binding.params)
        {
            return;
        }
        if self.reserve_session(&tab.id).is_ok() {
            tab.restore_after_close.set(false);
            binding.retry_on_activation.set(false);
            self.request_session(&tab.id);
        }
    }
}

/// Exercise the same failure handler as an unsuccessful child connection inside UI isolation.
#[cfg(debug_assertions)]
pub(super) fn reject_first_table_reconnect_for_qa() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};

    static REJECTED: AtomicBool = AtomicBool::new(false);
    std::env::var_os("SQARVO_UI_SCOPE").is_some()
        && std::env::var("SQARVO_QA_FAIL_FIRST_TABLE_RECONNECT").as_deref() == Ok("1")
        && !REJECTED.swap(true, Ordering::Relaxed)
}
