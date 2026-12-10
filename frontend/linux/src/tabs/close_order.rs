use std::collections::VecDeque;
use std::rc::Rc;

use gtk::glib;

use super::{ClosePrompt, OBJECTS_TAB_ID, TabHandle, TabSessionState, TabSet};

#[derive(Clone, Copy)]
pub(super) enum CloseRange {
    Only,
    Other,
    Left,
    Right,
    All,
}

pub(super) struct CloseBatch {
    remaining: VecDeque<String>,
    pub(super) waiting: Option<String>,
    active: Option<String>,
    active_position: u32,
    failed: bool,
    connection: Option<ConnectionClose>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ConnectionClosePlan {
    tabs: Vec<ReviewedTab>,
}

#[derive(PartialEq, Eq)]
struct ReviewedTab {
    id: String,
    title: String,
    prompt: ClosePrompt,
    revision: CloseDraftRevision,
    binding_generation: u64,
}

/// Local edit generations are independent of the count and wording in the prompt.
#[derive(PartialEq, Eq)]
enum CloseDraftRevision {
    Sql(u64, Option<(u64, u64)>, u64),
    Data(u64, u64),
    Design(u64),
    None,
}

impl CloseDraftRevision {
    fn capture(tab: &TabHandle) -> Self {
        if let Some(sql) = &tab.sql {
            let (editor, staged, input) = sql.close_draft_revision();
            Self::Sql(editor, staged, input)
        } else if let Some(data) = &tab.data {
            let (staged, input) = data.close_draft_revision();
            Self::Data(staged, input)
        } else if let Some(design) = &tab.design {
            Self::Design(design.page.draft_revision())
        } else {
            Self::None
        }
    }
}

impl ConnectionClosePlan {
    pub(crate) fn consequences(&self) -> impl Iterator<Item = String> + '_ {
        self.tabs
            .iter()
            .filter(|tab| tab.prompt.is_needed())
            .map(|tab| format!("{}\n{}", tab.title, tab.prompt.body))
    }
}

struct ConnectionClose {
    key: String,
    plan: ConnectionClosePlan,
    on_closed: Box<dyn FnOnce()>,
}

impl TabSet {
    pub(super) fn record_activation(&self) -> bool {
        let Some(id) = self.current_id() else {
            return false;
        };
        if self.activated_tab.borrow().as_ref() == Some(&id) {
            return false;
        }
        if let Some(batch) = self.close_batch.borrow_mut().as_mut() {
            // Explicit navigation can occur while an earlier release is pending.
            batch.active = Some(id.clone());
            batch.active_position = self.current_position().unwrap_or(0);
        }
        self.invalidate_editor_metadata();
        self.activated_tab.replace(Some(id.clone()));
        let mut mru = self.mru.borrow_mut();
        mru.retain(|previous| previous != &id);
        mru.push(id);
        true
    }

    pub(super) fn close_targets(&self, clicked: &str, range: CloseRange) -> Vec<String> {
        let visual = self.visual_tabs();
        let Some(clicked_position) = visual.iter().position(|tab| tab.id == clicked) else {
            return Vec::new();
        };
        visual
            .into_iter()
            .enumerate()
            .filter_map(|(index, tab)| {
                let matches = match range {
                    CloseRange::Only => index == clicked_position,
                    CloseRange::Other => index != clicked_position,
                    CloseRange::Left => index < clicked_position,
                    CloseRange::Right => index > clicked_position,
                    CloseRange::All => true,
                };
                (matches && tab.id != OBJECTS_TAB_ID).then(|| tab.id.clone())
            })
            .collect()
    }

    pub(super) fn close_batch(self: &Rc<Self>, targets: Vec<String>) {
        if targets.is_empty()
            || self.close_batch.borrow().is_some()
            || self.pending_close.borrow().is_some()
        {
            return;
        }
        self.start_close_batch(targets, None);
    }

    pub(crate) fn plan_connection_close(
        &self,
        key: &str,
    ) -> Result<ConnectionClosePlan, &'static str> {
        if self.close_batch.borrow().is_some()
            || self.pending_close.borrow().is_some()
            || self.view.is_transferring_page()
        {
            return Err(crate::l10n::t("object_tree.dlg_edit_wait_close"));
        }
        if let Some(reason) = self.connection_release_block_reason(key) {
            return Err(reason);
        }
        let mut tabs = Vec::new();
        for tab in self.tabs_for_connection(key) {
            if let Some(reason) = Self::close_block_reason(&tab) {
                return Err(reason);
            }
            if self.session_state(&tab.id) == Some(TabSessionState::Closing)
                && !self.close_requests.borrow().contains_key(&tab.id)
            {
                return Err(crate::l10n::t("tabs.query_release_unconfirmed"));
            }
            tabs.push(ReviewedTab {
                id: tab.id.clone(),
                title: tab.page.title().to_string(),
                prompt: Self::close_workspace_prompt(&tab),
                revision: CloseDraftRevision::capture(&tab),
                binding_generation: tab.binding.generation.get(),
            });
        }
        Ok(ConnectionClosePlan { tabs })
    }

    pub(crate) fn connection_release_block_reason(&self, key: &str) -> Option<&'static str> {
        let receipts = self.close_requests.borrow();
        let releases = self.session_release_owners.borrow();
        let mut blocked = false;
        for (id, _) in releases
            .iter()
            .filter(|(_, owners)| owners.iter().any(|owner| owner == key))
        {
            if !receipts.contains_key(id) {
                return Some(crate::l10n::t("tabs.query_release_unconfirmed"));
            }
            blocked = true;
        }
        blocked.then(|| crate::l10n::t("object_tree.dlg_edit_wait_close"))
    }

    pub(crate) fn close_tabs_for_connection(
        self: &Rc<Self>,
        key: &str,
        plan: ConnectionClosePlan,
        on_closed: impl FnOnce() + 'static,
    ) -> Result<(), &'static str> {
        if self.plan_connection_close(key)? != plan {
            return Err(crate::l10n::t("object_tree.dlg_edit_changed"));
        }
        let targets = plan.tabs.iter().map(|tab| tab.id.clone()).collect();
        self.start_close_batch(
            targets,
            Some(ConnectionClose {
                key: key.to_owned(),
                plan,
                on_closed: Box::new(on_closed),
            }),
        );
        Ok(())
    }

    pub(super) fn closing_connection_tabs(&self) -> bool {
        self.close_batch
            .borrow()
            .as_ref()
            .is_some_and(|batch| batch.connection.is_some())
    }

    pub(super) fn connection_close_approval(
        &self,
        tab: &TabHandle,
        prompt: &ClosePrompt,
    ) -> Option<bool> {
        let slot = self.close_batch.borrow();
        let connection = slot.as_ref()?.connection.as_ref()?;
        Some(
            tab.has_connection_to_close(&connection.key)
                && connection.plan.tabs.iter().any(|reviewed| {
                    reviewed.id == tab.id
                        && reviewed.binding_generation == tab.binding.generation.get()
                        && &reviewed.prompt == prompt
                        && reviewed.revision == CloseDraftRevision::capture(tab)
                }),
        )
    }

    fn start_close_batch(
        self: &Rc<Self>,
        targets: Vec<String>,
        connection: Option<ConnectionClose>,
    ) {
        self.close_batch.replace(Some(CloseBatch {
            remaining: targets.into(),
            waiting: None,
            active: self.current_id(),
            active_position: self.current_position().unwrap_or(0),
            failed: false,
            connection,
        }));
        self.advance_close_batch();
    }

    fn advance_close_batch(self: &Rc<Self>) {
        let (next, done) = {
            let mut slot = self.close_batch.borrow_mut();
            let Some(batch) = slot.as_mut().filter(|batch| batch.waiting.is_none()) else {
                return;
            };
            let next = std::iter::from_fn(|| batch.remaining.pop_front())
                .find(|id| self.by_id(id).is_some());
            batch.waiting.clone_from(&next);
            (next, batch.waiting.is_none())
        };
        if done {
            self.complete_close_batch();
        } else if let Some(id) = next
            && !self.close_workspace(&id)
        {
            self.close_batch_result(&id, false);
        }
    }

    pub(super) fn close_batch_result(self: &Rc<Self>, id: &str, closed: bool) {
        let mut slot = self.close_batch.borrow_mut();
        let Some(batch) = slot
            .as_mut()
            .filter(|batch| batch.waiting.as_deref() == Some(id))
        else {
            return;
        };
        batch.waiting.take();
        if !closed {
            batch.remaining.clear();
            batch.failed = true;
        }
        // The current close may be completing inside libadwaita's detach emission.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(tabs) = weak.upgrade() {
                tabs.advance_close_batch();
            }
        });
    }

    fn complete_close_batch(&self) {
        let Some(batch) = self.close_batch.take() else {
            return;
        };
        self.restore_after_close(batch.active.as_deref(), batch.active_position);
        if let Some(connection) = batch.connection.filter(|_| !batch.failed) {
            if let Some(reason) = self.connection_release_block_reason(&connection.key) {
                (self.context.command_feedback)(reason);
            } else if self.tabs_for_connection(&connection.key).is_empty() {
                (connection.on_closed)();
            } else {
                (self.context.command_feedback)(crate::l10n::t("object_tree.dlg_edit_changed"));
            }
        }
    }

    pub(super) fn restore_after_close(&self, previous: Option<&str>, position: u32) {
        let candidate = if self.page_count() == 1 {
            self.by_id(OBJECTS_TAB_ID).map(|tab| tab.page.clone())
        } else {
            previous
                .and_then(|id| self.by_id(id))
                .or_else(|| self.mru.borrow().iter().rev().find_map(|id| self.by_id(id)))
                .map(|tab| tab.page.clone())
                .or_else(|| self.page_at(position))
                .or_else(|| self.page_at(position.saturating_sub(1)))
        };
        if let Some(page) = candidate {
            self.select_page(&page);
        }
    }

    pub(super) fn hold_selection_during_batch(&self) {
        let batch = self.close_batch.borrow();
        let Some(batch) = batch.as_ref() else {
            return;
        };
        let target = batch
            .active
            .as_deref()
            .and_then(|id| self.by_id(id))
            .or_else(|| self.by_id(OBJECTS_TAB_ID));
        if let Some(tab) = target {
            self.view.set_selected_page(&tab.page);
        }
    }
}
