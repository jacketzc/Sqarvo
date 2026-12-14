//! Structure design workspace identity, leases, and read delivery.

mod page;
mod submission;
mod view;
mod view_data;

use super::*;
use crate::backend::schema::{Read, Response};
use crate::l10n;
use crate::proto::services::v1::{
    GetFieldCapabilitiesRequest, ReadSnapshotRequest, SchemaAvailability, SchemaObjectKind,
    SchemaSessionBinding, SchemaSessionPurpose, SchemaTarget,
};
use crate::table_design::{
    TableDesignPage,
    draft::{Draft, Submission},
};
use page::DesignPage;
use submission::PendingReadback;
use view::ViewDesignPage;

pub(super) struct DesignWorkspace {
    pub(super) page: Rc<dyn DesignPage>,
    view: Option<Rc<ViewDesignPage>>,
    data_run: RefCell<Option<view_data::ViewDataRun>>,
    refresh_after_data: Cell<bool>,
    browse_session: String,
    pub(super) profile_revision: u64,
    invalidated: Cell<bool>,
    retired: Cell<bool>,
    read: RefCell<Option<glib::JoinHandle<()>>>,
    committed: RefCell<Option<ResourceIdentity>>,
    draft_id: uuid::Uuid,
    pending_preview: RefCell<Option<(u64, Submission)>>,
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
        if self.data_run.take().is_some()
            && let Some(view) = &self.view
        {
            view.preview_failed(reason);
            return;
        }
        if self.pending_preview.take().is_some() {
            self.page
                .set_plan_feedback(Some(reason.to_owned()), false, false, false);
        } else if let Some(readback) = self.pending_readback.borrow().as_ref() {
            let (message, retry) = readback.interrupted_feedback();
            self.page
                .set_plan_feedback(Some(message), false, true, retry);
        } else {
            self.page.failed(reason);
        }
    }

    pub(super) fn disconnect(&self, reason: &str) {
        self.cancel_read();
        self.refresh_after_data.set(false);
        if let Some(view) = &self.view {
            view.mark_preview_stale();
            if self.data_run.take().is_some() {
                view.preview_failed(reason);
            }
        }
        self.pending_preview.take();
        if !self.applying.get() {
            if let Some(readback) = self.pending_readback.borrow().as_ref() {
                let (message, retry) = readback.interrupted_feedback();
                self.page
                    .set_plan_feedback(Some(message), false, true, retry);
            } else {
                self.page.set_plan_feedback(None, false, false, false);
            }
        }
        self.page.disconnected(reason);
    }
}

pub(super) fn raw_title(name: &str, existing: bool, view: bool) -> String {
    if name.is_empty() {
        l10n::t(if view {
            "view_design.new_view"
        } else {
            "table_design.new_table"
        })
        .to_owned()
    } else if existing {
        l10n::tf("table_design.title", &[("name", name.to_owned())])
    } else {
        name.to_owned()
    }
}

fn target_kind(kind: i32) -> SchemaObjectKind {
    if kind == ObjectKind::View as i32 {
        SchemaObjectKind::View
    } else {
        SchemaObjectKind::Table
    }
}

impl TabHandle {
    pub(super) fn view_data_preview_in_flight(&self) -> bool {
        self.design
            .as_ref()
            .is_some_and(|design| design.data_run.borrow().is_some())
    }

    pub(super) fn raw_title(&self) -> String {
        match (&self.kind, &self.design) {
            (TabKind::Design { resource, .. }, Some(design)) => raw_title(
                &design.page.name(),
                design.committed.borrow().is_some(),
                resource.object.kind == ObjectKind::View as i32,
            ),
            (TabKind::Table { .. }, _) => self
                .current_data_resource()
                .map_or_else(|| self.kind.raw_name(), |resource| resource.object.name),
            _ => self.kind.raw_name(),
        }
    }

    pub(super) fn current_design_resource(&self) -> Option<ResourceIdentity> {
        let design = self.design.as_ref()?;
        (!design.retired.get())
            .then(|| design.committed.borrow().clone())
            .flatten()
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
    pub(super) fn resume_design_after_release(self: &Rc<Self>, tab_id: &str) -> bool {
        let Some(tab) = self.by_id(tab_id) else {
            return false;
        };
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return false;
        };
        if !tab.restore_after_close.replace(false) {
            return false;
        }
        if self.backend_ready.get()
            && tab.close_phase.get() == ClosePhase::Idle
            && self.design_owner_current(resource, design)
            && self.reserve_session(tab_id).is_ok()
        {
            self.request_session(tab_id);
        } else {
            design
                .page
                .disconnected(l10n::t("table_design.disconnected"));
        }
        true
    }

    /// Open a design scoped to the captured object or create an independent local draft.
    pub(crate) fn open_design(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        reference: &ObjectRef,
        existing: bool,
        new_view: bool,
    ) -> Result<(), String> {
        let Some(registry) = self.context.registry.as_ref().filter(|registry| {
            registry.owns_browse_object(profile, reference)
                && registry
                    .profile_database_params(profile, revision, &reference.catalog)
                    .is_some()
        }) else {
            return Err(crate::l10n::t("object_tree.target_unavailable").to_owned());
        };
        let mut resource = ResourceIdentity::new(profile, reference);
        if !existing
            && registry.is_postgresql(profile)
            && reference.kind == ObjectKind::Schema as i32
        {
            resource.object.schema.clone_from(&reference.name);
            resource.object.kind = ObjectKind::Table as i32;
        }
        if new_view {
            resource.object.kind = ObjectKind::View as i32;
        }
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
        let changed = {
            let set = Rc::downgrade(self);
            let id = id.clone();
            move || {
                let set = set.clone();
                let id = id.clone();
                // Title observers may still see a page that is committing editor state.
                glib::idle_add_local_once(move || {
                    if let Some(set) = set.upgrade()
                        && set.by_id(&id).is_some()
                    {
                        set.refresh_tab_names();
                        set.publish_title();
                    }
                });
            }
        };
        let name = if existing { &reference.name } else { "" };
        let scope = scope_label(&resource.object);
        let (page, view): (Rc<dyn DesignPage>, _) =
            if resource.object.kind == ObjectKind::View as i32 {
                let driver = self
                    .context
                    .registry
                    .as_ref()
                    .and_then(|registry| registry.saved(profile))
                    .map(|saved| saved.driver);
                let view = ViewDesignPage::new(name, &scope, existing, driver.as_deref(), changed);
                (view.clone(), Some(view))
            } else {
                (TableDesignPage::new(name, &scope, changed), None)
            };
        if let Some(view) = &view {
            let action = |stop| {
                let owner = Rc::downgrade(self);
                let id = id.clone();
                Box::new(move || {
                    if let Some(owner) = owner.upgrade()
                        && let Some(tab) = owner.by_id(&id)
                    {
                        if stop {
                            owner.stop_view_data_preview(&tab);
                        } else {
                            owner.start_view_data_preview(&tab);
                        }
                    }
                }) as Box<dyn Fn()>
            };
            view.set_preview_actions(action(false), action(true));
        }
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
                view,
                data_run: RefCell::new(None),
                refresh_after_data: Cell::new(false),
                browse_session: reference.session_id.clone(),
                profile_revision: revision,
                invalidated: Cell::new(false),
                retired: Cell::new(false),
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
            session_generation: Cell::new(None),
            table_binding: None,
            binding_settled: Cell::new(false),
            restore_after_close: Cell::new(false),
            binding_failure: RefCell::new(None),
            connection_label: RefCell::new(None),
            name_fields: Cell::new(0),
            sql_summary: RefCell::new(None),
            dispatched_sql: RefCell::new(None),
            trace: RefCell::new(Vec::new()),
            catalog: QueryCatalog::new(None),
            binding: QueryBinding::new(profile),
            driver: RefCell::new(None),
        });
        page.set_retry(Box::new({
            let set = Rc::downgrade(self);
            let id = id.clone();
            move || {
                let Some(set) = set.upgrade() else { return };
                let Some(tab) = set.by_id(&id) else { return };
                let Some(design) = tab.design.as_ref() else {
                    return;
                };
                if design.pending_readback.borrow().is_some() {
                    set.read_committed_design(&tab);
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
        }));
        page.set_plan_action(Box::new({
            let set = Rc::downgrade(self);
            let id = id.clone();
            move || {
                if let Some(set) = set.upgrade()
                    && let Some(tab) = set.by_id(&id)
                {
                    set.save_design(&tab);
                }
            }
        }));
        if let Some(view) = tab.design.as_ref().and_then(|design| design.view.as_ref()) {
            let owner = Rc::downgrade(self);
            let id = tab.id.clone();
            let editor = view.query_editor();
            assist::install_for_view(self, &tab.id, editor, move || {
                let owner = owner.upgrade()?;
                let tab = owner.current()?;
                if id != tab.id || tab.close_phase.get() != ClosePhase::Idle {
                    return None;
                }
                let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                else {
                    return None;
                };
                let view = design.view.as_ref()?;
                if !view.query_editor().view().is_editable()
                    || !owner.design_owner_current(resource, design)
                {
                    return None;
                }
                Some(assist::ViewCompletionContext {
                    profile: resource.profile_id.clone(),
                    browse_session: design.browse_session.clone(),
                    catalog: resource.object.catalog.clone(),
                    driver: Some(view.query_editor().dialect_id()),
                    profile_revision: design.profile_revision,
                    structure_epoch: view.completion_epoch(),
                })
            });
        }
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
            && !design.retired.get()
            && self.context.registry.as_ref().is_some_and(|registry| {
                registry
                    .saved(&resource.profile_id)
                    .is_some_and(|saved| saved.revision == design.profile_revision)
                    && registry
                        .browse_session_for_object(&resource.profile_id, &resource.object)
                        .as_deref()
                        == Some(&design.browse_session)
            })
    }

    pub(super) fn invalidate_stale_designs(&self) {
        for tab in self.tabs() {
            if let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                && !design.invalidated.get()
                && !design.retired.get()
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
                    kind: ObjectKind::try_from(reference.kind).unwrap_or(ObjectKind::Table),
                    reference,
                }),
            }
        } else {
            let scope = &resource.object;
            let postgresql = self
                .context
                .registry
                .as_ref()
                .is_some_and(|registry| registry.is_postgresql(&resource.profile_id));
            let kind = if postgresql || scope.schema.is_empty() {
                CatalogKind::Database
            } else {
                CatalogKind::Schema
            };
            TabPin::QueryCatalog {
                connection_key: resource.profile_id.clone(),
                query_session: None,
                kind,
                name: Some(if postgresql {
                    scope.catalog.clone()
                } else {
                    scope.name.clone()
                }),
            }
        }
    }

    pub(super) fn read_design(self: &Rc<Self>, tab: &TabHandle) {
        self.load_design(tab, false);
    }

    fn load_design(self: &Rc<Self>, tab: &TabHandle, check_dirty: bool) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        if !self.design_owner_current(resource, design) {
            return;
        }
        if self.dispatch_view_data_preview(tab) {
            return;
        }
        if let Some((revision, submission)) = design.pending_preview.take() {
            self.request_design_plan(tab, revision, submission);
            return;
        }
        if design.pending_readback.borrow().is_some() {
            self.read_committed_design(tab);
            return;
        }
        let preserve_draft = design.page.dirty();
        if preserve_draft && !check_dirty {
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
                        kind: target_kind(reference.kind) as i32,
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
        if !preserve_draft {
            design.page.loading();
        }
        let set = Rc::downgrade(self);
        let id = tab.id.clone();
        let driver = tab.driver();
        let worker = self.context.worker.clone();
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                let requested = match &read {
                    Read::Snapshot { request, .. } => request.target.clone(),
                    _ => None,
                };
                let mut response = worker.read_schema(read).await;
                if let Ok(Response::Snapshot(snapshot)) = &response
                    && snapshot.target != requested
                {
                    response = Err(l10n::t("object_tree.target_unavailable").to_owned());
                }
                if !preserve_draft && let Ok(Response::Snapshot(snapshot)) = &mut response {
                    view::format_snapshot_query(snapshot, driver.as_deref()).await;
                }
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
                    Ok(Response::Snapshot(snapshot)) if snapshot.exists && !preserve_draft => {
                        design.page.ready_snapshot(*snapshot, driver.as_deref());
                    }
                    Ok(Response::Snapshot(snapshot))
                        if !snapshot.exists
                            && snapshot.coverage.get("existence")
                                == Some(&(SchemaAvailability::Available as i32)) =>
                    {
                        set.retire_design(&tab, design, resource);
                    }
                    _ if preserve_draft => return,
                    Ok(Response::Capabilities(capabilities)) => {
                        design.page.ready_draft(capabilities);
                    }
                    Err(error) => design.page.failed(&error),
                    Ok(_) => design.page.failed(l10n::t("table_design.plan_evidence")),
                }
                set.refresh_current();
            })));
    }

    pub(super) fn invalidate_design_snapshot(self: &Rc<Self>, tab: &TabHandle, missing: bool) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        // Committed readback owns its own target and must settle first.
        if design.applying.get() || design.pending_readback.borrow().is_some() {
            return;
        }
        if !missing && tab.view_data_preview_in_flight() {
            design.refresh_after_data.set(true);
            return;
        }
        design.cancel_read();
        design.pending_preview.take();
        if missing {
            self.retire_design(tab, design, resource);
        } else if design.page.dirty() {
            design.page.set_plan_feedback(
                Some(l10n::t("view_design.changed").to_owned()),
                false,
                true,
                false,
            );
            self.load_design(tab, true);
        } else {
            design.page.set_plan_feedback(None, false, false, false);
            self.read_design(tab);
        }
    }

    fn retire_design(
        &self,
        tab: &TabHandle,
        design: &DesignWorkspace,
        resource: &ResourceIdentity,
    ) {
        design.retired.set(true);
        if let Some(view) = &design.view {
            view.mark_preview_stale();
            if design.data_run.take().is_some() {
                view.preview_failed(l10n::t("view_design.missing"));
            }
        }
        let reason = if resource.object.kind == ObjectKind::View as i32 {
            "view_design.missing"
        } else {
            "table_design.missing_table"
        };
        design
            .page
            .set_plan_feedback(Some(l10n::t(reason).to_owned()), false, true, false);
        self.close_session(&tab.id);
        tab.session.replace(None);
        tab.session_attempt.set(None);
        self.publish_tab_tooltip(tab);
    }

    pub(crate) fn unsaved_design_tabs(&self) -> Vec<String> {
        self.tabs()
            .into_iter()
            .filter(|tab| tab.has_unsaved_design())
            .map(|tab| tab.page.title().to_string())
            .collect()
    }

    pub(super) fn invalidate_view_data_preview(&self, tab: &TabHandle, change: &structure::Change) {
        let sqlite = tab.driver().as_deref() == Some("sqlite");
        if let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
            && let Some(view) = &design.view
            && change.affects_view_data_preview(&resource.object.catalog, None, sqlite)
        {
            view.invalidate_structure(change, &resource.object.catalog, sqlite);
        }
    }
}
