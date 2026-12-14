//! Shared structure commands use the same session slots and object ownership as workspaces.

use futures_util::future::{Either, select};
use tokio::sync::oneshot;

use super::*;
use crate::backend::schema::{self, Read, Response, SettlementError};
use crate::backend::worker::StructureSession;
use crate::l10n;
use crate::proto::services::v1::{
    PreviewPlanRequest, PreviewPlanResponse, ReadSnapshotRequest, ReadSnapshotResponse,
    SchemaDraftStep, SchemaObjectKind, SchemaOperation, SchemaOperationState, SchemaSessionBinding,
    SchemaSessionPurpose, SchemaTarget, schema_draft_step::Action,
};
use crate::schema_settlement::{busy_dialog, loading, message, operation_feedback};
use crate::table_design::plan::present_plan;

const MAX_OBJECTS: usize = 8;

pub(super) struct Opening {
    attempt: u64,
    ready: oneshot::Sender<Result<String, String>>,
}

/// The user-visible operation dialog owns this slot until cancellation or settlement.
/// The slot itself remains charged until the worker confirms physical disconnection.
struct Lease {
    tabs: Weak<TabSet>,
    id: String,
    session: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(tabs) = self.tabs.upgrade() {
            tabs.schema_opening.borrow_mut().remove(&self.id);
            tabs.close_session(&self.id);
        }
    }
}

fn target_of(reference: &ObjectRef) -> SchemaTarget {
    SchemaTarget {
        catalog: reference.catalog.clone(),
        schema: (!reference.schema.is_empty()).then(|| reference.schema.clone()),
        name: reference.name.clone(),
        kind: if reference.kind == ObjectKind::View as i32 {
            SchemaObjectKind::View
        } else {
            SchemaObjectKind::Table
        } as i32,
    }
}

fn object_matches(reference: &ObjectRef, target: &SchemaTarget) -> bool {
    let kind = match SchemaObjectKind::try_from(target.kind).ok() {
        Some(SchemaObjectKind::Table) => ObjectKind::Table,
        Some(SchemaObjectKind::View) => ObjectKind::View,
        _ => return false,
    };
    reference.kind == kind as i32
        && reference.name == target.name
        && namespace_matches(reference, target)
}

fn namespace_matches(reference: &ObjectRef, target: &SchemaTarget) -> bool {
    reference.catalog == target.catalog
        && reference.schema == target.schema.as_deref().unwrap_or_default()
}

impl Lease {
    async fn read_snapshot(
        &self,
        tabs: &TabSet,
        target: SchemaTarget,
    ) -> Result<ReadSnapshotResponse, String> {
        let response = tabs
            .context
            .worker
            .read_schema(Read::Snapshot {
                tab_id: self.id.clone(),
                request: ReadSnapshotRequest {
                    session_id: self.session.clone(),
                    target: Some(target.clone()),
                },
            })
            .await?;
        match response {
            Response::Snapshot(snapshot) if snapshot.target.as_ref() == Some(&target) => {
                Ok(*snapshot)
            }
            _ => Err(target_unavailable()),
        }
    }
}

pub(super) fn target_unavailable() -> String {
    l10n::t("object_tree.target_unavailable").to_owned()
}

pub(super) fn structure_session(
    binding: SchemaSessionBinding,
    driver: &str,
    catalog: &str,
    schema: &str,
) -> Option<StructureSession> {
    let mysql_catalog = if driver == "mysql" {
        if !crate::workspace_context::mysql_managed_catalog(catalog, schema) {
            return None;
        }
        Some(catalog.to_owned())
    } else {
        None
    };
    Some(StructureSession {
        binding,
        mysql_catalog,
    })
}

impl TabSet {
    pub(super) fn deliver_schema_session(
        &self,
        id: &str,
        attempt: u64,
        session: Result<String, String>,
    ) -> bool {
        let Some(opening) = self.take_schema_opening(id, attempt) else {
            return false;
        };
        if self.session_state(id) == Some(TabSessionState::Opening) {
            if session.is_ok() {
                self.session_slots.borrow_mut().insert(
                    id.to_owned(),
                    (self.backend_pid.get(), TabSessionState::Established),
                );
            } else {
                self.session_slots.borrow_mut().remove(id);
            }
        }
        if opening.ready.send(session).is_err() {
            self.close_session(id);
        }
        true
    }

    pub(super) fn schema_release_uncertain(&self, id: &str, attempt: u64, error: &str) -> bool {
        let Some(opening) = self.take_schema_opening(id, attempt) else {
            return false;
        };
        self.session_slots.borrow_mut().insert(
            id.to_owned(),
            (self.backend_pid.get(), TabSessionState::Closing),
        );
        self.report_unconfirmed_release(id, error);
        let _ = opening
            .ready
            .send(Err(l10n::t("tabs.query_release_unconfirmed").to_owned()));
        true
    }

    fn take_schema_opening(&self, id: &str, attempt: u64) -> Option<Opening> {
        let mut openings = self.schema_opening.borrow_mut();
        if openings.get(id)?.attempt != attempt {
            return None;
        }
        openings.remove(id)
    }

    async fn open_schema_lease(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        target: &SchemaTarget,
    ) -> Result<Lease, String> {
        let registry = self
            .context
            .registry
            .as_ref()
            .ok_or_else(target_unavailable)?;
        let params = registry
            .profile_database_params(profile, revision, &target.catalog)
            .filter(|_| self.backend_ready.get())
            .ok_or_else(target_unavailable)?;
        let structure = structure_session(
            SchemaSessionBinding {
                profile_id: profile.to_owned(),
                profile_revision: revision,
                purpose: SchemaSessionPurpose::Structure as i32,
            },
            &params.driver_id,
            &target.catalog,
            target.schema.as_deref().unwrap_or_default(),
        )
        .ok_or_else(target_unavailable)?;
        let attempt = NEXT_SESSION_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut lease = Lease {
            tabs: Rc::downgrade(self),
            id: format!("schema-command-{attempt}"),
            session: String::new(),
        };
        self.reserve_session(&lease.id)?;
        let (ready, receive) = oneshot::channel();
        self.schema_opening
            .borrow_mut()
            .insert(lease.id.clone(), Opening { attempt, ready });
        if !self.context.worker.open_tab_session(
            &lease.id,
            attempt,
            profile,
            params,
            l10n::t("object_tree.schema_session"),
            Some(structure),
        ) {
            self.session_slots.borrow_mut().remove(&lease.id);
            return Err(target_unavailable());
        }
        match select(receive, glib::timeout_future(Duration::from_secs(15))).await {
            Either::Left((reply, _)) => {
                lease.session = reply.map_err(|_| target_unavailable())??
            }
            Either::Right(_) => return Err(l10n::t("table_design.read_timeout").to_owned()),
        }
        Ok(lease)
    }

    pub(super) fn copy_schema_to_query(self: &Rc<Self>, text: &str) {
        if let Ok(id) = self.new_query_tab_for_target(TargetState::None)
            && let Some(tab) = self.by_id(&id)
            && let Some(page) = &tab.sql
        {
            page.set_sql(text);
        }
    }

    pub(crate) fn has_schema_apply_in_flight(&self) -> bool {
        self.schema_applying.get() || self.tabs().iter().any(|tab| tab.schema_design_busy())
    }

    /// Check local drafts and work already using related resources on other physical sessions.
    pub(super) fn guard_schema_plan(
        &self,
        owner_tab: &str,
        profile: &str,
        plan: &PreviewPlanResponse,
    ) -> Result<(), String> {
        if plan.steps.is_empty()
            || plan
                .steps
                .iter()
                .any(|step| step.affected_targets.is_empty() || step.target.is_none())
        {
            return Err(target_unavailable());
        }
        let related = |reference: &ObjectRef| {
            plan.steps.iter().any(|step| {
                step.affected_targets.iter().any(|target| {
                    object_matches(reference, target)
                        || (!step.dependencies.is_empty() && namespace_matches(reference, target))
                })
            })
        };
        let rename_source = match plan.steps.as_slice() {
            [step] if step.action == "rename_table" => step.target.as_ref(),
            _ => None,
        };
        for tab in self.tabs() {
            if tab.id == owner_tab || tab.bound_connection() != profile {
                continue;
            }
            let reason = match (&tab.kind, &tab.data, &tab.sql) {
                (TabKind::Table { .. }, Some(data), _)
                    if !data.structure_is_missing()
                        && tab
                            .current_data_resource()
                            .is_some_and(|resource| related(&resource.object)) =>
                {
                    if data.schema_has_pending_edits() {
                        Some("object_tree.schema_conflict_data")
                    } else if data.schema_has_activity() {
                        Some("object_tree.schema_conflict_activity")
                    } else {
                        None
                    }
                }
                (_, _, Some(query)) => {
                    let edit = query.schema_edit_target();
                    if query.has_pending_result_edits() && edit.as_ref().is_none_or(related) {
                        Some("object_tree.schema_conflict_results")
                    } else if tab.session().is_some()
                        && (query.transaction_gate().is_some()
                            || query.schema_has_cursor()
                            || query.write_outcome_unknown())
                    {
                        // Arbitrary SQL and open cursors can refer to qualified
                        // objects outside the query's default catalog.
                        Some("object_tree.schema_conflict_activity")
                    } else {
                        None
                    }
                }
                _ if tab.current_design_resource().is_some_and(|resource| {
                    related(&resource.object)
                        && (tab.has_unsaved_design()
                            || !rename_source
                                .is_some_and(|source| object_matches(&resource.object, source)))
                }) =>
                {
                    Some("object_tree.schema_conflict_design")
                }
                _ => None,
            };
            if let Some(reason) = reason {
                return Err(l10n::tf(reason, &[("tab", tab.page.title().to_string())]));
            }
        }
        Ok(())
    }

    pub(crate) fn review_object_schema(
        self: &Rc<Self>,
        profile: String,
        revision: u64,
        objects: Vec<ObjectRef>,
        action: Action,
        current: Guard,
    ) {
        if objects.is_empty() || objects.len() > MAX_OBJECTS {
            self.schema_message(
                l10n::t("table_design.save_blocked"),
                l10n::t("object_tree.schema_batch_limit"),
            );
            return;
        }
        let tabs = Rc::clone(self);
        glib::spawn_future_local(async move {
            let busy = tabs.schema_loading("object_tree.schema_preparing");
            let result = tabs
                .prepare_object_schema(&profile, revision, objects, action)
                .await;
            drop(busy);
            let (lease, plan) = match result {
                Ok(prepared) if current() => prepared,
                Ok(_) => return,
                Err(error) => {
                    tabs.schema_message(l10n::t("table_design.save_blocked"), &error);
                    return;
                }
            };
            let deadline =
                std::time::Instant::now() + Duration::from_secs(u64::from(plan.valid_for_seconds));
            let apply_plan = plan.clone();
            let owner = Rc::clone(&tabs);
            let copy_owner = Rc::downgrade(&tabs);
            let driver = tabs
                .context
                .registry
                .as_ref()
                .and_then(|registry| registry.saved(&profile))
                .map(|saved| saved.driver);
            let settlement_driver = driver.clone();
            present_plan(
                &tabs.root,
                &plan,
                driver.as_deref(),
                move || {
                    if std::time::Instant::now() >= deadline {
                        owner.schema_message(
                            l10n::t("table_design.save_blocked"),
                            l10n::t("table_design.plan_stale"),
                        );
                        return;
                    }
                    if !current()
                        || owner.has_schema_apply_in_flight()
                        || owner.session_state(&lease.id) != Some(TabSessionState::Established)
                    {
                        owner.schema_message(
                            l10n::t("table_design.save_blocked"),
                            &target_unavailable(),
                        );
                        return;
                    }
                    if let Err(error) = owner.guard_schema_plan(&lease.id, &profile, &apply_plan) {
                        owner.schema_message(l10n::t("table_design.save_blocked"), &error);
                        return;
                    }
                    owner.schema_applying.set(true);
                    let busy = busy_dialog(&owner.root, &apply_plan, settlement_driver.as_deref());
                    glib::spawn_future_local(async move {
                        let result =
                            schema::settle(&owner.context.worker, &lease.session, &apply_plan)
                                .await;
                        owner.schema_applying.set(false);
                        drop(busy);
                        drop(lease);
                        match result {
                            Ok(operation) => {
                                let rename = owner.migrate_confirmed_rename(
                                    &profile,
                                    &apply_plan,
                                    &operation,
                                );
                                owner.dispatch_structure_receipt(
                                    &profile,
                                    revision,
                                    None,
                                    &operation,
                                    rename,
                                    Some(&apply_plan),
                                );
                                match SchemaOperationState::try_from(operation.state) {
                                    Ok(SchemaOperationState::Succeeded) => (),
                                    Ok(SchemaOperationState::Partial) => {
                                        owner.schema_message(
                                            l10n::t("table_design.save_failed"),
                                            &operation_feedback(&operation),
                                        );
                                    }
                                    Ok(SchemaOperationState::Failed) => owner.schema_message(
                                        l10n::t("table_design.save_failed"),
                                        &operation_feedback(&operation),
                                    ),
                                    _ => owner.schema_message(
                                        l10n::t("table_design.save_unconfirmed"),
                                        l10n::t("table_design.save_result_unavailable"),
                                    ),
                                }
                            }
                            Err(SettlementError::Unresolved(_)) => {
                                owner.dispatch_uncertain_structure(
                                    &profile,
                                    revision,
                                    None,
                                    &apply_plan,
                                );
                                owner.schema_message(
                                    l10n::t("table_design.save_unconfirmed"),
                                    l10n::t("table_design.save_result_unavailable"),
                                );
                            }
                            Err(error) => owner.schema_message(
                                l10n::t("table_design.save_failed"),
                                &error.to_string(),
                            ),
                        }
                    });
                },
                move |text| {
                    if let Some(tabs) = copy_owner.upgrade() {
                        tabs.copy_schema_to_query(&text);
                    }
                },
            );
        });
    }

    pub(in crate::tabs) async fn read_schema_observation(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        target: SchemaTarget,
    ) -> Result<ReadSnapshotResponse, String> {
        let lease = self.open_schema_lease(profile, revision, &target).await?;
        lease.read_snapshot(self, target).await
    }

    async fn prepare_object_schema(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        objects: Vec<ObjectRef>,
        action: Action,
    ) -> Result<(Lease, PreviewPlanResponse), String> {
        let Some(first) = objects.first() else {
            return Err(target_unavailable());
        };
        if objects.iter().any(|object| object.catalog != first.catalog) {
            return Err(target_unavailable());
        }
        let lease = self
            .open_schema_lease(profile, revision, &target_of(first))
            .await?;
        let mut steps = Vec::with_capacity(objects.len());
        for object in objects {
            let snapshot = lease.read_snapshot(self, target_of(&object)).await?;
            if !snapshot.exists {
                let key = if object.kind == ObjectKind::View as i32 {
                    "data_page.structure_missing"
                } else {
                    "table_design.missing_table"
                };
                return Err(l10n::t(key).to_owned());
            }
            steps.push(SchemaDraftStep {
                snapshot_id: snapshot.snapshot_id,
                action: Some(action.clone()),
            });
        }
        let response = self
            .context
            .worker
            .read_schema(Read::Preview(PreviewPlanRequest {
                session_id: lease.session.clone(),
                draft_id: uuid::Uuid::new_v4().to_string(),
                revision: 1,
                steps,
            }))
            .await?;
        match response {
            Response::Plan(plan) => Ok((lease, plan)),
            _ => Err(target_unavailable()),
        }
    }

    fn migrate_confirmed_rename<'a>(
        self: &Rc<Self>,
        profile: &str,
        plan: &'a PreviewPlanResponse,
        operation: &SchemaOperation,
    ) -> Option<(&'a SchemaTarget, &'a SchemaTarget)> {
        let [step] = plan.steps.as_slice() else {
            return None;
        };
        if operation.state != SchemaOperationState::Succeeded as i32
            || step.action != "rename_table"
        {
            return None;
        }
        let [source, destination] = step.affected_targets.as_slice() else {
            return None;
        };
        let proof = operation.readback.iter().find(|proof| {
            proof.exists
                && proof.target.as_ref() == Some(destination)
                && proof.identity_evidence.is_some()
        });
        if let Some(proof) = proof
            && operation
                .readback
                .iter()
                .any(|proof| !proof.exists && proof.target.as_ref() == Some(source))
        {
            self.refresh_renamed_design(profile, source, destination, proof);
            Some((source, destination))
        } else {
            self.freeze_renamed_design(profile, source);
            None
        }
    }

    fn schema_message(&self, title: &str, text: &str) {
        message(&self.root, title, text);
    }

    fn schema_loading(&self, label: &'static str) -> crate::schema_settlement::Progress {
        loading(&self.root, l10n::t(label))
    }
}
