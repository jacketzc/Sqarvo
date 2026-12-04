//! Table design workspace identity, leases, and read delivery.

mod submission;

use super::*;
use crate::backend::schema::{Read, Response};
use crate::l10n;
use crate::proto::services::v1::{
    GetFieldCapabilitiesRequest, ReadSnapshotRequest, SchemaObjectKind, SchemaSessionBinding,
    SchemaSessionPurpose, SchemaTarget,
};
use crate::table_design::{
    TableDesignPage,
    draft::{Draft, Submission},
};
use submission::PendingReadback;

pub(super) struct DesignWorkspace {
    pub(super) page: Rc<TableDesignPage>,
    browse_session: String,
    profile_revision: u64,
    invalidated: Cell<bool>,
    read: RefCell<Option<glib::JoinHandle<()>>>,
    committed: RefCell<Option<ResourceIdentity>>,
    draft_id: uuid::Uuid,
    pending_preview: RefCell<Option<(u64, Submission, bool)>>,
    pending_readback: RefCell<Option<PendingReadback>>,
    applying: Cell<bool>,
}

impl DesignWorkspace {
    pub(super) fn binding(&self, profile_id: &str) -> SchemaSessionBinding {
        SchemaSessionBinding {
            profile_id: profile_id.to_owned(),
            profile_revision: self.profile_revision,
            purpose: SchemaSessionPurpose::Structure as i32,
        }
    }

    pub(super) fn cancel_read(&self) {
        if let Some(task) = self.read.take() {
            task.abort();
        }
    }

    pub(super) fn session_failed(&self, reason: &str) {
        if self.pending_preview.take().is_some() {
            self.page
                .set_plan_feedback(Some(reason.to_owned()), false, false, false);
        } else {
            self.page.failed(reason);
        }
    }

    pub(super) fn disconnect(&self, reason: &str) {
        self.cancel_read();
        self.pending_preview.take();
        if !self.applying.get() {
            self.page.set_plan_feedback(None, false, false, false);
        }
        self.page.disconnected(reason);
    }
}

pub(super) fn raw_title(name: &str, existing: bool) -> String {
    if name.is_empty() {
        l10n::t("table_design.new_table").to_owned()
    } else if existing {
        l10n::tf("table_design.title", &[("name", name.to_owned())])
    } else {
        name.to_owned()
    }
}

impl TabHandle {
    pub(super) fn raw_title(&self) -> String {
        match (&self.kind, &self.design) {
            (TabKind::Design { .. }, Some(design)) => {
                raw_title(&design.page.name(), design.committed.borrow().is_some())
            }
            _ => self.kind.raw_name(),
        }
    }

    pub(super) fn current_design_resource(&self) -> Option<ResourceIdentity> {
        self.design.as_ref()?.committed.borrow().clone()
    }

    pub(super) fn schema_design_busy(&self) -> bool {
        self.design
            .as_ref()
            .is_some_and(|design| design.applying.get())
    }

    pub(crate) fn has_unsaved_design(&self) -> bool {
        self.design
            .as_ref()
            .is_some_and(|design| design.page.dirty())
    }
}

impl TabSet {
    /// Open a design scoped to the captured object or create an independent local draft.
    pub(crate) fn open_design(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        reference: &ObjectRef,
        existing: bool,
    ) -> Result<(), String> {
        let resource = ResourceIdentity::new(profile, reference);
        if existing
            && let Some(tab) = self.tabs().into_iter().find(|tab| {
                tab.current_design_resource().as_ref() == Some(&resource)
                    && tab
                        .design
                        .as_ref()
                        .is_some_and(|design| self.design_owner_current(&resource, design))
            })
        {
            self.select_page(&tab.page);
            return Ok(());
        }
        let seq = self.next_tab_seq.get();
        let id = format!("tab-d{seq}");
        if existing {
            self.reserve_session(&id)?;
        }
        self.next_tab_seq.set(seq + 1);
        let page = TableDesignPage::new(
            if existing { &reference.name } else { "" },
            &scope_label(reference),
            {
                let set = Rc::downgrade(self);
                let id = id.clone();
                move || {
                    if let Some(set) = set.upgrade() {
                        // The page may still be committing its editor state.
                        let set = Rc::downgrade(&set);
                        let id = id.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(set) = set.upgrade()
                                && set.by_id(&id).is_some()
                            {
                                set.refresh_tab_names();
                                set.publish_title();
                            }
                        });
                    }
                }
            },
        );
        let committed = existing.then(|| resource.clone());
        let kind = TabKind::Design { resource, existing };
        let tab_page = if qa::design_layout_container() {
            self.view
                .add_page(&qa::WorkspaceLayoutContainer::new(page.widget()), None)
        } else {
            self.view.add_page(page.widget(), None)
        };
        tab_page.set_title(&kind.title());
        tab_page.set_icon(Some(&gtk::gio::ThemedIcon::new(
            crate::icons::object_design(crate::layout::current_tier()),
        )));
        let tab = Rc::new(TabHandle {
            id: id.clone(),
            kind,
            page: tab_page.clone(),
            data: None,
            sql: None,
            design: Some(DesignWorkspace {
                page: Rc::clone(&page),
                browse_session: reference.session_id.clone(),
                profile_revision: revision,
                invalidated: Cell::new(false),
                read: RefCell::new(None),
                committed: RefCell::new(committed),
                draft_id: uuid::Uuid::new_v4(),
                pending_preview: RefCell::new(None),
                pending_readback: RefCell::new(None),
                applying: Cell::new(false),
            }),
            session: RefCell::new(None),
            pending_open: RefCell::new(None),
            close_phase: Cell::new(ClosePhase::Idle),
            session_attempt: Cell::new(None),
            binding_settled: Cell::new(false),
            restore_after_close: Cell::new(false),
            binding_failure: RefCell::new(None),
            connection_label: RefCell::new(None),
            name_fields: Cell::new(0),
            sql_summary: RefCell::new(None),
            query_started: Cell::new(None),
            query_timing: Cell::new(None),
            trace: RefCell::new(Vec::new()),
            catalog: QueryCatalog::new(None),
            binding: QueryBinding::new(profile),
            driver: RefCell::new(None),
        });
        page.set_retry({
            let set = Rc::downgrade(self);
            let id = id.clone();
            move || {
                let Some(set) = set.upgrade() else { return };
                let Some(tab) = set.by_id(&id) else { return };
                let Some(design) = tab.design.as_ref() else {
                    return;
                };
                if design.pending_readback.borrow().is_some() {
                    set.retry_design_readback(&tab);
                    return;
                }
                if tab.current_design_resource().is_some() && tab.session().is_none() {
                    if set.backend_ready.get()
                        && !set.session_slots.borrow().contains_key(&id)
                        && set.reserve_session(&id).is_ok()
                    {
                        if let Some(design) = tab.design.as_ref() {
                            design.page.loading();
                        }
                        set.request_session(&id);
                    }
                } else {
                    set.read_design(&tab);
                }
            }
        });
        page.set_plan_action({
            let set = Rc::downgrade(self);
            let id = id.clone();
            move || {
                if let Some(set) = set.upgrade()
                    && let Some(tab) = set.by_id(&id)
                {
                    set.preview_design(&tab);
                }
            }
        });
        self.tabs.borrow_mut().push(Rc::clone(&tab));
        self.refresh_tab_names();
        self.select_page(&tab_page);
        if existing {
            page.loading();
            self.request_session(&id);
        } else {
            self.read_design(&tab);
        }
        Ok(())
    }

    pub(super) fn design_owner_current(
        &self,
        resource: &ResourceIdentity,
        design: &DesignWorkspace,
    ) -> bool {
        !design.invalidated.get()
            && self.context.registry.as_ref().is_some_and(|registry| {
                registry
                    .saved(&resource.profile_id)
                    .is_some_and(|saved| saved.revision == design.profile_revision)
                    && registry.session_for_key(&resource.profile_id).as_deref()
                        == Some(&design.browse_session)
            })
    }

    pub(super) fn invalidate_stale_designs(&self) {
        for tab in self.tabs() {
            if let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                && !design.invalidated.get()
                && !self.design_owner_current(resource, design)
            {
                design.invalidated.set(true);
                design.disconnect(l10n::t("table_design.context_changed"));
                self.close_session(&tab.id);
                tab.session.replace(None);
                tab.session_attempt.set(None);
                self.publish_tab_tooltip(&tab);
            }
        }
    }

    pub(super) fn design_pin(&self, tab: &TabHandle, resource: &ResourceIdentity) -> TabPin {
        let Some(design) = tab
            .design
            .as_ref()
            .filter(|d| self.design_owner_current(resource, d))
        else {
            return TabPin::Table { entry: None };
        };
        if let Some(actual) = tab.current_design_resource() {
            let mut reference = actual.object;
            reference.session_id.clone_from(&design.browse_session);
            TabPin::Table {
                entry: Some(TableEntry {
                    display_name: reference.name.clone(),
                    kind: ObjectKind::Table,
                    reference,
                }),
            }
        } else {
            let scope = &resource.object;
            let kind = if scope.schema.is_empty() {
                CatalogKind::Database
            } else {
                CatalogKind::Schema
            };
            TabPin::QueryCatalog {
                connection_key: resource.profile_id.clone(),
                query_session: None,
                kind,
                name: Some(scope.name.clone()),
            }
        }
    }

    pub(super) fn read_design(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        if !self.design_owner_current(resource, design) {
            return;
        }
        if let Some((revision, submission, save)) = design.pending_preview.take() {
            self.request_design_plan(tab, revision, submission, save, None);
            return;
        }
        if design.pending_readback.borrow().is_some() {
            self.read_committed_design(tab);
            return;
        }
        if design.page.dirty() {
            return;
        }
        let session = tab.session();
        let read = if let Some(actual) = tab.current_design_resource() {
            let Some(session_id) = session.clone() else {
                return;
            };
            let reference = &actual.object;
            Read::Snapshot {
                tab_id: tab.id.clone(),
                request: ReadSnapshotRequest {
                    session_id,
                    target: Some(SchemaTarget {
                        catalog: reference.catalog.clone(),
                        schema: (!reference.schema.is_empty()).then(|| reference.schema.clone()),
                        kind: SchemaObjectKind::Table as i32,
                        name: reference.name.clone(),
                    }),
                },
            }
        } else {
            Read::Capabilities(GetFieldCapabilitiesRequest {
                session_id: design.browse_session.clone(),
            })
        };
        design.cancel_read();
        design.page.loading();
        let set = Rc::downgrade(self);
        let id = tab.id.clone();
        let worker = self.context.worker.clone();
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                let response = worker.read_schema(read).await;
                let Some(set) = set.upgrade() else { return };
                let Some(tab) = set.by_id(&id) else { return };
                let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                else {
                    return;
                };
                if tab.session() != session || !set.design_owner_current(resource, design) {
                    return;
                }
                match response {
                    Ok(Response::Snapshot(snapshot)) if snapshot.exists => {
                        design.page.ready(Draft::from_snapshot(*snapshot));
                    }
                    Ok(Response::Snapshot(_)) => {
                        design.page.failed(l10n::t("table_design.missing_table"))
                    }
                    Ok(Response::Capabilities(capabilities)) => {
                        design
                            .page
                            .ready(Draft::new(String::new(), Some(capabilities)));
                    }
                    Err(error) => design.page.failed(&error),
                    Ok(_) => design.page.failed(l10n::t("table_design.plan_evidence")),
                }
                set.refresh_current();
            })));
    }

    pub(crate) fn unsaved_design_tabs(&self) -> Vec<String> {
        self.tabs()
            .into_iter()
            .filter(|tab| tab.has_unsaved_design())
            .map(|tab| tab.page.title().to_string())
            .collect()
    }
}
