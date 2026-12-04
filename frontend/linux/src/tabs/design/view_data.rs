//! View preview requests are bound to an immutable draft and a workspace session.

use super::*;
use crate::proto::services::v1::{CancelViewPreviewRequest, PreviewViewDataRequest};

pub(super) struct ViewDataRun {
    id: String,
    revision: u64,
    sql: String,
    session: Option<String>,
}

impl TabSet {
    pub(super) fn start_view_data_preview(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        let Some(view) = design.view.as_ref() else {
            return;
        };
        if design.data_run.borrow().is_some()
            || !self.backend_ready.get()
            || !self.design_owner_current(resource, design)
            || design.applying.get()
            || design.pending_readback.borrow().is_some()
        {
            return;
        }
        let Some((sql, revision)) = view.start_preview() else {
            return;
        };
        view.begin_preview();
        if tab.session().is_none() {
            if self.session_slots.borrow().contains_key(&tab.id) {
                view.preview_failed(l10n::t("table_design.read_busy"));
                return;
            }
            if let Err(error) = self.reserve_session(&tab.id) {
                view.preview_failed(&error);
                return;
            }
        }
        design.data_run.replace(Some(ViewDataRun {
            id: uuid::Uuid::new_v4().to_string(),
            revision,
            sql,
            session: None,
        }));
        if tab.session().is_some() {
            self.dispatch_view_data_preview(tab);
        } else {
            self.request_session(&tab.id);
        }
    }

    /// Dispatch once the reserved session has been confirmed.
    pub(super) fn dispatch_view_data_preview(self: &Rc<Self>, tab: &TabHandle) -> bool {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return false;
        };
        let (Some(view), Some(session)) = (&design.view, tab.session()) else {
            return false;
        };
        let mut pending = design.data_run.borrow_mut();
        let Some(run) = pending.as_mut() else {
            return false;
        };
        if run.session.is_some() {
            return true;
        }
        let request = PreviewViewDataRequest {
            session_id: session.clone(),
            request_id: run.id.clone(),
            catalog: resource.object.catalog.clone(),
            sql: std::mem::take(&mut run.sql),
        };
        run.session = Some(session.clone());
        drop(pending);
        view.preview_dispatched();
        let worker = self.context.worker.clone();
        let owner = Rc::downgrade(self);
        let id = tab.id.clone();
        glib::spawn_future_local(async move {
            let request_id = request.request_id.clone();
            let outcome = worker
                .read_schema(Read::ViewData {
                    tab_id: id.clone(),
                    request,
                })
                .await;
            let Some(tabs) = owner.upgrade() else { return };
            let Some(tab) = tabs.by_id(&id) else { return };
            let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
                return;
            };
            if tab.session().as_deref() != Some(&session)
                || !tabs.design_owner_current(resource, design)
                || design
                    .data_run
                    .borrow()
                    .as_ref()
                    .is_none_or(|run| run.id != request_id)
            {
                return;
            }
            let Some(run) = design.data_run.take() else {
                return;
            };
            let Some(view) = design.view.as_ref() else {
                return;
            };
            match outcome {
                Ok(Response::ViewData(data)) => view.preview_completed(data, run.revision),
                Ok(Response::ViewDataRejected(reason)) => view.preview_failed(&reason),
                _ => {
                    view.preview_failed(l10n::t("view_design.preview_unverified"));
                    // Keep the slot until actual release if the transport
                    // could not confirm the end of execution.
                    tabs.close_session(&tab.id);
                    tab.session.replace(None);
                    tab.session_attempt.set(None);
                }
            }
            if design.refresh_after_data.replace(false) {
                tabs.invalidate_design_snapshot(&tab, false);
            }
            tabs.refresh_current();
        });
        true
    }

    pub(in crate::tabs) fn stop_view_data_preview(self: &Rc<Self>, tab: &TabHandle) {
        let Some(design) = &tab.design else { return };
        let Some(view) = &design.view else { return };
        let pending = design.data_run.borrow();
        let Some(run) = pending.as_ref() else { return };
        let Some(session) = run.session.clone() else {
            drop(pending);
            design.data_run.take();
            self.close_session(&tab.id);
            tab.session_attempt.set(None);
            view.preview_cancelled_before_dispatch();
            return;
        };
        if !view.can_stop_preview() {
            return;
        }
        let request = CancelViewPreviewRequest {
            session_id: session,
            request_id: run.id.clone(),
        };
        drop(pending);
        view.preview_stopping();
        let worker = self.context.worker.clone();
        let owner = Rc::downgrade(self);
        let id = tab.id.clone();
        glib::spawn_future_local(async move {
            let request_id = request.request_id.clone();
            let result = worker
                .read_schema(Read::CancelViewData {
                    tab_id: id.clone(),
                    request,
                })
                .await;
            if !matches!(result, Ok(Response::ViewDataStopRequested))
                && let Some(tabs) = owner.upgrade()
                && let Some(tab) = tabs.by_id(&id)
                && let Some(design) = &tab.design
                && design
                    .data_run
                    .borrow()
                    .as_ref()
                    .is_some_and(|run| run.id == request_id)
                && let Some(view) = &design.view
            {
                view.preview_stop_unconfirmed();
            }
        });
    }

    /// Let native cancellation settle before a window or tab close can discard
    /// the result surface or its session ownership.
    pub(crate) fn stop_running_view_previews(self: &Rc<Self>) -> bool {
        let mut busy = false;
        for tab in self.tabs() {
            if tab.view_data_preview_in_flight() {
                self.stop_view_data_preview(&tab);
                busy |= tab.view_data_preview_in_flight();
            }
        }
        busy
    }
}
