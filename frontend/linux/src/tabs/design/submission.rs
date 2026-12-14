//! Preview, confirmation and readback for an individual structure draft.

use std::time::{Duration, Instant};

use super::*;
use crate::backend::schema::{self, SettlementError};
use crate::backend::worker::WorkerHandle;
use crate::proto::services::v1::{
    GetOperationRequest, PreviewPlanRequest, PreviewPlanResponse, ReadSnapshotResponse,
    SchemaDraftStep, SchemaOperation, SchemaOperationState, SchemaRecoveryEvidence,
    SchemaStepState, schema_draft_step::Action,
};
use crate::schema_settlement::{busy_dialog, confirmed_warning, message, operation_feedback};
use crate::table_design::plan::present_plan;

#[derive(Clone)]
pub(super) struct PendingReadback {
    target: SchemaTarget,
    expected: Option<ExpectedReadback>,
    partial_reason: Option<String>,
    confirmed_warning: Option<&'static str>,
    mariadb_create: Option<Action>,
    creation: Option<CreationOperation>,
}

#[derive(Clone)]
struct CreationOperation {
    lookup: GetOperationRequest,
    profile_revision: u64,
}

impl CreationOperation {
    fn proof(
        &self,
        operation: &SchemaOperation,
        target: &SchemaTarget,
    ) -> Option<ExpectedReadback> {
        if operation.operation_id != self.lookup.operation_id
            || operation.original_session_id != self.lookup.session_id
            || operation.profile_revision != self.profile_revision
            || operation.state != SchemaOperationState::Succeeded as i32
            || !matches!(operation.steps.as_slice(), [step]
                if step.state == SchemaStepState::Confirmed as i32
                    && step.target.as_ref() == Some(target))
        {
            return None;
        }
        let proof = operation.readback.iter().find(|proof| {
            proof.target.as_ref() == Some(target) && proof.exists && !proof.fingerprint.is_empty()
        })?;
        Some(ExpectedReadback {
            fingerprint: proof.fingerprint.clone(),
            identity_evidence: None,
            creation_evidence: Some(
                proof
                    .creation_evidence
                    .as_ref()
                    .filter(|id| !id.is_empty())?
                    .clone(),
            ),
        })
    }
}

#[derive(Clone)]
struct ExpectedReadback {
    fingerprint: String,
    identity_evidence: Option<String>,
    creation_evidence: Option<String>,
}

impl ExpectedReadback {
    fn from_evidence(proof: &SchemaRecoveryEvidence, mariadb_create: bool) -> Option<Self> {
        let identity_evidence = proof.identity_evidence.clone().filter(|id| !id.is_empty());
        (!proof.fingerprint.is_empty() && (identity_evidence.is_some() || mariadb_create)).then(
            || Self {
                fingerprint: proof.fingerprint.clone(),
                identity_evidence,
                creation_evidence: None,
            },
        )
    }
}

impl PendingReadback {
    async fn refresh_creation_proof(&mut self, worker: &WorkerHandle) {
        if self.expected.is_none()
            && let Some(creation) = &self.creation
            && let Ok(Response::Operation(operation)) = worker
                .read_schema(Read::Operation(creation.lookup.clone()))
                .await
        {
            self.expected = creation.proof(&operation, &self.target);
        }
    }

    pub(super) fn interrupted_feedback(&self) -> (String, bool) {
        self.partial_reason.as_ref().map_or_else(
            || {
                (
                    l10n::t("table_design.committed_readback_failed").to_owned(),
                    true,
                )
            },
            |reason| (reason.clone(), false),
        )
    }

    async fn matches(&self, snapshot: &ReadSnapshotResponse) -> bool {
        let Some(native) = snapshot
            .native_definition
            .as_ref()
            .filter(|ddl| !ddl.is_empty())
        else {
            return false;
        };
        if !snapshot.exists
            || snapshot.fingerprint.is_empty()
            || snapshot.target.as_ref() != Some(&self.target)
            || snapshot.columns.is_empty()
        {
            return false;
        }
        if let Some(proof) = self.expected.as_ref() {
            return snapshot.fingerprint == proof.fingerprint
                && if let Some(creation) = &proof.creation_evidence {
                    snapshot.creation_evidence.as_ref() == Some(creation)
                } else {
                    proof.identity_evidence.is_none()
                        || snapshot.identity_evidence == proof.identity_evidence
                };
        }
        // MariaDB can recover a fresh logical baseline for a strict create
        // whose confirmed write session could not return its structure.
        match self.mariadb_create.as_ref() {
            Some(Action::CreateTable(table)) => {
                crate::table_design::draft::matches_plain_creation(snapshot, table)
            }
            Some(Action::CreateView(query))
                if snapshot.coverage.get("native_definition")
                    == Some(&(SchemaAvailability::Available as i32))
                    && snapshot
                        .options
                        .get("security_type")
                        .is_some_and(|security| security == "INVOKER") =>
            {
                use sqarvo_sql_analysis::{
                    MAX_BYTES, Profile, matches_strict_create_view_definition, try_job,
                };
                if native.len() > MAX_BYTES || query.len() > MAX_BYTES {
                    return false;
                }
                let profile = Profile::from_driver(Some("mariadb"));
                let (native, query) = (native.clone(), query.clone());
                gtk::gio::spawn_blocking(move || {
                    try_job(|| {
                        matches_strict_create_view_definition(
                            &native,
                            &query,
                            profile,
                            &std::sync::atomic::AtomicBool::new(false),
                        )
                    })
                })
                .await
                .is_ok_and(|result| result == Some(true))
            }
            _ => false,
        }
    }
}

async fn read_session_snapshot(
    worker: &WorkerHandle,
    tab_id: &str,
    session_id: &str,
    target: &SchemaTarget,
) -> Option<ReadSnapshotResponse> {
    match worker
        .read_schema(Read::Snapshot {
            tab_id: tab_id.to_owned(),
            request: ReadSnapshotRequest {
                session_id: session_id.to_owned(),
                target: Some(target.clone()),
            },
        })
        .await
    {
        Ok(Response::Snapshot(snapshot)) => Some(*snapshot),
        _ => None,
    }
}

struct ConfirmedPlan {
    session: String,
    deadline: Instant,
    plan: PreviewPlanResponse,
    action: Action,
}

fn resource_for_target(profile: &str, target: &SchemaTarget) -> ResourceIdentity {
    ResourceIdentity::new(
        profile,
        &ObjectRef {
            session_id: String::new(),
            catalog: target.catalog.clone(),
            schema: target.schema.clone().unwrap_or_default(),
            name: target.name.clone(),
            kind: if target.kind == SchemaObjectKind::View as i32 {
                ObjectKind::View as i32
            } else {
                ObjectKind::Table as i32
            },
        },
    )
}

impl TabSet {
    pub(super) fn save_design(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        if !self.design_owner_current(resource, design) || !self.backend_ready.get() {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.context_changed").to_owned()),
                false,
                false,
                false,
            );
            return;
        }
        let (revision, submission) = match Rc::clone(&design.page).prepare_submission() {
            Ok(input) => input,
            Err(key) => {
                design
                    .page
                    .set_plan_feedback(Some(l10n::t(key).to_owned()), false, false, false);
                return;
            }
        };
        if tab.session().is_none() {
            if self.session_slots.borrow().contains_key(&tab.id) {
                design.page.set_plan_feedback(
                    Some(l10n::t("table_design.read_busy").to_owned()),
                    false,
                    false,
                    false,
                );
                return;
            }
            if let Err(error) = self.reserve_session(&tab.id) {
                design
                    .page
                    .set_plan_feedback(Some(error), false, false, false);
                return;
            }
            design.pending_preview.replace(Some((revision, submission)));
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.plan_working").to_owned()),
                true,
                false,
                false,
            );
            self.request_session(&tab.id);
        } else {
            self.request_design_plan(tab, revision, submission);
        }
    }

    pub(super) fn request_design_plan(
        self: &Rc<Self>,
        tab: &TabHandle,
        revision: u64,
        submission: Submission,
    ) {
        let (TabKind::Design { resource, .. }, Some(design), Some(session)) =
            (&tab.kind, &tab.design, tab.session())
        else {
            return;
        };
        if !design.page.revision_is(revision) {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.plan_stale").to_owned()),
                false,
                false,
                false,
            );
            return;
        }
        let target = SchemaTarget {
            catalog: resource.object.catalog.clone(),
            schema: (!resource.object.schema.is_empty()).then(|| resource.object.schema.clone()),
            kind: target_kind(resource.object.kind) as i32,
            name: submission.target_name.clone(),
        };
        let set = Rc::downgrade(self);
        let id = tab.id.clone();
        let request_id = design.draft_id.to_string();
        let worker = self.context.worker.clone();
        design.cancel_read();
        design.page.set_plan_feedback(
            Some(l10n::t("table_design.plan_working").to_owned()),
            true,
            false,
            false,
        );
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                let result = async {
                    let response = worker
                        .read_schema(Read::Snapshot {
                            tab_id: id.clone(),
                            request: ReadSnapshotRequest {
                                session_id: session.clone(),
                                target: Some(target.clone()),
                            },
                        })
                        .await?;
                    let Response::Snapshot(snapshot) = response else {
                        return Err(l10n::t("table_design.plan_evidence").to_owned());
                    };
                    if snapshot.snapshot_id.is_empty() || snapshot.target.as_ref() != Some(&target) {
                        return Err(l10n::t("table_design.plan_evidence").to_owned());
                    }
                    match &submission.baseline {
                        Some(original)
                            if !snapshot.exists
                                || snapshot.fingerprint != original.fingerprint
                                || snapshot.identity_evidence.as_ref()
                                    != Some(&original.identity_evidence) =>
                        {
                            return Err(l10n::t("table_design.plan_stale").to_owned());
                        }
                        None if snapshot.exists => {
                            return Err(l10n::t("table_design.target_exists").to_owned());
                        }
                        _ => {}
                    }
                    match worker
                        .read_schema(Read::Preview(PreviewPlanRequest {
                            session_id: session.clone(),
                            draft_id: request_id,
                            revision,
                            steps: vec![SchemaDraftStep {
                                snapshot_id: snapshot.snapshot_id,
                                action: Some(submission.action.clone()),
                            }],
                        }))
                        .await?
                    {
                        Response::Plan(plan)
                            if plan.revision == revision
                                && matches!(plan.steps.as_slice(), [step]
                                    if step.target.as_ref() == Some(&target)
                                    && step.affected_targets.as_slice() == std::slice::from_ref(&target))
                                && !plan.plan_id.is_empty()
                                && !plan.operation_id.is_empty() =>
                        {
                            Ok(plan)
                        }
                        _ => Err(l10n::t("table_design.plan_evidence").to_owned()),
                    }
                }
                .await;

                let Some(set) = set.upgrade() else { return };
                let Some(tab) = set.by_id(&id) else { return };
                let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                else {
                    return;
                };
                if tab.session().as_deref() != Some(&session)
                    || !set.design_owner_current(resource, design)
                {
                    return;
                }
                if !design.page.revision_is(revision)
                    || set.current().is_none_or(|current| current.id != id)
                {
                    design.page.set_plan_feedback(
                        Some(l10n::t("table_design.plan_stale").to_owned()),
                        false,
                        false,
                        false,
                    );
                    return;
                }
                let plan = match result {
                    Ok(plan) => plan,
                    Err(error) => {
                        design
                            .page
                            .set_plan_feedback(Some(error), false, false, false);
                        return;
                    }
                };
                design.page.set_plan_feedback(None, false, false, false);
                let driver = tab.driver();
                let confirmation = ConfirmedPlan {
                    session,
                    deadline: Instant::now()
                        + Duration::from_secs(u64::from(plan.valid_for_seconds)),
                    plan: plan.clone(),
                    action: submission.action,
                };
                let apply_set = Rc::downgrade(&set);
                let copy_set = apply_set.clone();
                present_plan(
                    &design.page.take_plan_parent(),
                    &plan,
                    driver.as_deref(),
                    move || {
                        if let Some(set) = apply_set.upgrade()
                            && let Some(tab) = set.by_id(&id)
                        {
                            set.confirm_design_plan(&tab, confirmation);
                        }
                    },
                    move |sql| {
                        if let Some(set) = copy_set.upgrade() {
                            set.copy_schema_to_query(&sql);
                        }
                    },
                );
            })));
    }

    fn confirm_design_plan(self: &Rc<Self>, tab: &TabHandle, confirmation: ConfirmedPlan) {
        let ConfirmedPlan {
            session,
            deadline,
            plan,
            action,
        } = confirmation;
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        if self.has_schema_apply_in_flight() {
            return;
        }
        if !design.page.revision_is(plan.revision)
            || tab.session().as_deref() != Some(&session)
            || !self.design_owner_current(resource, design)
            || self.current().is_none_or(|current| current.id != tab.id)
        {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.plan_stale").to_owned()),
                false,
                false,
                false,
            );
            return;
        }
        if Instant::now() >= deadline {
            let reason = l10n::t("table_design.plan_stale");
            design
                .page
                .set_plan_feedback(Some(reason.to_owned()), false, false, false);
            self.present_design_message(tab, reason);
            return;
        }
        if let Err(message) = self.guard_schema_plan(&tab.id, &resource.profile_id, &plan) {
            design
                .page
                .set_plan_feedback(Some(message), false, false, false);
            return;
        }
        design.applying.set(true);
        design.page.set_plan_feedback(
            Some(l10n::t("table_design.applying").to_owned()),
            true,
            true,
            false,
        );
        let busy = busy_dialog(design.page.widget(), &plan, tab.driver().as_deref());
        let worker = self.context.worker.clone();
        let set = Rc::downgrade(self);
        let id = tab.id.clone();
        glib::spawn_future_local(async move {
            let result = schema::settle(&worker, &session, &plan).await;
            drop(busy);
            let Some(set) = set.upgrade() else { return };
            let Some(tab) = set.by_id(&id) else { return };
            let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
                return;
            };
            design.applying.set(false);
            match result {
                Ok(operation) => {
                    set.finish_design_operation(&tab, &plan, &session, action, operation)
                }
                Err(SettlementError::Rejected(message)) => {
                    set.present_design_message(&tab, &message);
                    design
                        .page
                        .set_plan_feedback(Some(message), false, false, false);
                }
                Err(SettlementError::Unresolved(_)) => {
                    set.dispatch_uncertain_structure(
                        &resource.profile_id,
                        design.profile_revision,
                        Some(&tab.id),
                        &plan,
                    );
                    set.handle_unverified_design(&tab);
                }
            }
        });
    }

    fn handle_unverified_design(&self, tab: &TabHandle) {
        if let Some(design) = &tab.design {
            let reason = l10n::t("table_design.save_result_unavailable");
            design
                .page
                .set_plan_feedback(Some(reason.to_owned()), false, false, false);
            if self.current().is_some_and(|current| current.id == tab.id) {
                message(
                    design.page.widget(),
                    l10n::t("table_design.save_unconfirmed"),
                    reason,
                );
            }
        }
    }

    fn finish_design_operation(
        self: &Rc<Self>,
        tab: &TabHandle,
        plan: &PreviewPlanResponse,
        session: &str,
        action: Action,
        operation: SchemaOperation,
    ) {
        let Some(design) = tab.design.as_ref() else {
            return;
        };
        let TabKind::Design { resource, .. } = &tab.kind else {
            return;
        };
        let state = SchemaOperationState::try_from(operation.state);
        self.dispatch_structure_change(
            &resource.profile_id,
            design.profile_revision,
            Some(&tab.id),
            &operation,
        );
        match state {
            Ok(SchemaOperationState::Failed) => {
                design.page.set_plan_feedback(
                    Some(operation_feedback(&operation)),
                    false,
                    false,
                    false,
                );
                self.present_design_message(tab, &operation_feedback(&operation));
                return;
            }
            Ok(SchemaOperationState::Succeeded | SchemaOperationState::Partial) => {}
            _ => {
                self.handle_unverified_design(tab);
                return;
            }
        }

        if state == Ok(SchemaOperationState::Succeeded) {
            design.page.acknowledge_saved_structure();
        }
        let Some(target) = plan.steps.first().and_then(|step| step.target.clone()) else {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.committed_readback_failed").to_owned()),
                false,
                true,
                false,
            );
            self.present_readback_failure(tab);
            return;
        };
        let partial = state == Ok(SchemaOperationState::Partial);
        let strict_create = !partial
            && matches!(plan.steps.as_slice(), [step]
            if matches!(step.action.as_str(), "create_table" | "create_view"));
        let driver = tab.driver();
        let mariadb_create = strict_create && driver.as_deref() == Some("mariadb");
        // MySQL strict creation requires independent native identity on
        // readback. Keep the MariaDB-only logical-baseline recovery separate.
        let mysql_create = strict_create
            && driver.as_deref() == Some("mysql")
            && operation.original_session_id == session
            && operation.profile_revision == design.profile_revision
            && state == Ok(SchemaOperationState::Succeeded)
            && matches!(operation.steps.as_slice(), [step]
                if step.target.as_ref() == Some(&target)
                && step.state == SchemaStepState::Confirmed as i32);
        let creation =
            (strict_create && driver.as_deref() == Some("sqlite")).then(|| CreationOperation {
                lookup: GetOperationRequest {
                    session_id: session.to_owned(),
                    operation_id: plan.operation_id.clone(),
                },
                profile_revision: design.profile_revision,
            });
        let expected = if let Some(creation) = &creation {
            creation.proof(&operation, &target)
        } else if strict_create && !mariadb_create && !mysql_create {
            None
        } else {
            operation
                .readback
                .iter()
                .find(|item| item.target.as_ref() == Some(&target) && item.exists && !partial)
                .and_then(|proof| ExpectedReadback::from_evidence(proof, mariadb_create))
        };
        design.pending_readback.replace(Some(PendingReadback {
            target,
            expected,
            partial_reason: partial.then(|| operation_feedback(&operation)),
            confirmed_warning: confirmed_warning(&operation),
            mariadb_create: mariadb_create.then_some(action),
            creation,
        }));
        self.read_committed_design(tab);
    }

    pub(super) fn read_committed_design(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        let Some(mut expected) = design.pending_readback.borrow().clone() else {
            return;
        };
        if !self.design_owner_current(resource, design) {
            self.set_design_readback_failure(tab);
            return;
        }
        let session = tab.session();
        if expected
            .creation
            .as_ref()
            .is_some_and(|creation| session.as_deref() != Some(creation.lookup.session_id.as_str()))
        {
            self.set_design_readback_failure(tab);
            return;
        }
        let profile = resource.profile_id.clone();
        let revision = design.profile_revision;
        let driver = tab.driver();
        Self::set_design_readback_pending(design);
        let set = Rc::downgrade(self);
        let worker = self.context.worker.clone();
        let id = tab.id.clone();
        design.cancel_read();
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                expected.refresh_creation_proof(&worker).await;
                let mut observed = match session.as_deref() {
                    Some(session) => {
                        read_session_snapshot(&worker, &id, session, &expected.target).await
                    }
                    None => None,
                };
                let needs_session = observed.is_none() && expected.creation.is_none();
                let mut matches = match observed.as_ref() {
                    Some(snapshot) => expected.matches(snapshot).await,
                    None => false,
                };
                for delay in [250, 750] {
                    if matches || (observed.is_some() && expected.partial_reason.is_some()) {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(delay)).await;
                    let Some(owner) = set.upgrade() else { return };
                    let Some(tab) = owner.by_id(&id) else { return };
                    let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                    else {
                        return;
                    };
                    if !owner.design_owner_current(resource, design) {
                        return;
                    }
                    let snapshot = if let Some(creation) = &expected.creation {
                        let original_session = creation.lookup.session_id.clone();
                        if tab.session().as_deref() != Some(original_session.as_str()) {
                            break;
                        }
                        expected.refresh_creation_proof(&worker).await;
                        read_session_snapshot(&worker, &id, &original_session, &expected.target)
                            .await
                    } else {
                        owner
                            .read_schema_observation(&profile, revision, expected.target.clone())
                            .await
                            .ok()
                    };
                    if let Some(snapshot) = snapshot {
                        matches = expected.matches(&snapshot).await;
                        observed = Some(snapshot);
                    }
                }
                if matches && let Some(snapshot) = observed.as_mut() {
                    view::format_snapshot_query(snapshot, driver.as_deref()).await;
                }
                let Some(set) = set.upgrade() else { return };
                let Some(tab) = set.by_id(&id) else { return };
                let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                else {
                    return;
                };
                if !set.design_owner_current(resource, design) {
                    return;
                }
                if expected.creation.is_some() && tab.session() != session {
                    set.set_design_readback_failure(&tab);
                    return;
                }
                if matches
                    && let Some(snapshot) = observed
                    && set.install_committed_structure(
                        &tab,
                        &resource.profile_id,
                        &expected.target,
                        snapshot,
                        expected.confirmed_warning,
                    )
                {
                    if needs_session && tab.session() == session {
                        set.rebind_after_readback(&tab, session.is_some());
                    }
                    return;
                }
                if let Some(reason) = expected.partial_reason {
                    design
                        .page
                        .set_plan_feedback(Some(reason.clone()), false, true, false);
                    set.present_design_message(&tab, &reason);
                } else {
                    set.set_design_readback_failure(&tab);
                }
            })));
    }

    fn rebind_after_readback(self: &Rc<Self>, tab: &TabHandle, had_session: bool) {
        if had_session || self.session_state(&tab.id) == Some(TabSessionState::Closing) {
            tab.restore_after_close.set(true);
            tab.session.replace(None);
            tab.session_attempt.set(None);
            if had_session {
                self.close_session(&tab.id);
            }
        } else if self.reserve_session(&tab.id).is_ok() {
            self.request_session(&tab.id);
        }
    }

    fn install_committed_structure(
        &self,
        tab: &TabHandle,
        profile: &str,
        target: &SchemaTarget,
        snapshot: ReadSnapshotResponse,
        warning: Option<&'static str>,
    ) -> bool {
        let Some(design) = tab.design.as_ref() else {
            return false;
        };
        let identity = resource_for_target(profile, target);
        if self.tabs().iter().any(|other| {
            other.id != tab.id && other.current_design_resource().as_ref() == Some(&identity)
        }) {
            return false;
        }
        design.committed.replace(Some(identity));
        design.pending_readback.take();
        design
            .page
            .install_readback(snapshot, tab.driver().as_deref());
        design.page.set_plan_feedback(
            Some(
                warning
                    .unwrap_or_else(|| l10n::t("table_design.operation_succeeded"))
                    .to_owned(),
            ),
            false,
            false,
            false,
        );
        self.refresh_tab_names();
        self.publish_tab_tooltip(tab);
        self.refresh_current();
        true
    }

    fn set_design_readback_pending(design: &DesignWorkspace) {
        design.page.set_plan_feedback(
            Some(l10n::t("table_design.plan_working").to_owned()),
            true,
            true,
            false,
        );
    }

    fn set_design_readback_failure(self: &Rc<Self>, tab: &TabHandle) {
        if let Some(design) = tab.design.as_ref() {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.committed_readback_failed").to_owned()),
                false,
                true,
                true,
            );
        }
        self.present_readback_failure(tab);
    }

    fn present_design_message(&self, tab: &TabHandle, text: &str) {
        if self.current().is_some_and(|current| current.id == tab.id)
            && let Some(design) = tab.design.as_ref()
        {
            message(
                design.page.widget(),
                l10n::t("table_design.save_failed"),
                text,
            );
        }
    }

    fn present_readback_failure(&self, tab: &TabHandle) {
        let Some(design) = tab
            .design
            .as_ref()
            .filter(|_| self.current().is_some_and(|current| current.id == tab.id))
        else {
            return;
        };
        message(
            design.page.widget(),
            l10n::t("table_design.operation_succeeded"),
            l10n::t("table_design.committed_readback_failed"),
        );
    }

    pub(in crate::tabs) fn freeze_renamed_design(&self, profile: &str, source: &SchemaTarget) {
        let source = resource_for_target(profile, source);
        for tab in self.tabs() {
            if tab.current_design_resource().as_ref() == Some(&source)
                && let Some(design) = tab.design.as_ref()
            {
                design.cancel_read();
                design.page.set_plan_feedback(
                    Some(l10n::t("table_design.committed_readback_failed").to_owned()),
                    false,
                    true,
                    false,
                );
            }
        }
    }

    pub(in crate::tabs) fn refresh_renamed_design(
        self: &Rc<Self>,
        profile: &str,
        source: &SchemaTarget,
        destination: &SchemaTarget,
        evidence: &SchemaRecoveryEvidence,
    ) {
        let source = resource_for_target(profile, source);
        let Some(tab) = self.tabs().into_iter().find(|tab| {
            tab.current_design_resource().as_ref() == Some(&source) && !tab.has_unsaved_design()
        }) else {
            return;
        };
        let Some(design) = tab.design.as_ref() else {
            return;
        };
        if !evidence.exists
            || evidence.target.as_ref() != Some(destination)
            || evidence.identity_evidence.is_none()
            || evidence.fingerprint.is_empty()
        {
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.committed_readback_failed").to_owned()),
                false,
                true,
                false,
            );
            return;
        }
        design.pending_readback.replace(Some(PendingReadback {
            target: destination.clone(),
            expected: evidence.identity_evidence.clone().map(|identity_evidence| {
                ExpectedReadback {
                    fingerprint: evidence.fingerprint.clone(),
                    identity_evidence: Some(identity_evidence),
                    creation_evidence: None,
                }
            }),
            partial_reason: None,
            confirmed_warning: None,
            mariadb_create: None,
            creation: None,
        }));
        self.read_committed_design(&tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_create_readback_requires_the_original_identity() {
        for kind in [SchemaObjectKind::Table, SchemaObjectKind::View] {
            let target = SchemaTarget {
                catalog: "main".into(),
                schema: None,
                name: "created".into(),
                kind: kind as i32,
            };
            let mut proof = SchemaRecoveryEvidence {
                target: Some(target.clone()),
                exists: true,
                fingerprint: "same structure".into(),
                identity_evidence: None,
                creation_evidence: None,
            };
            let lookup = GetOperationRequest {
                operation_id: "same operation".into(),
                session_id: "original session".into(),
            };
            let mut pending = PendingReadback {
                target: target.clone(),
                expected: None,
                partial_reason: None,
                confirmed_warning: None,
                mariadb_create: None,
                creation: Some(CreationOperation {
                    lookup: lookup.clone(),
                    profile_revision: 1,
                }),
            };
            let mut snapshot = ReadSnapshotResponse {
                target: Some(target.clone()),
                exists: true,
                columns: vec![Default::default()],
                native_definition: Some("same definition".into()),
                fingerprint: proof.fingerprint.clone(),
                identity_evidence: Some("original object".into()),
                ..Default::default()
            };

            assert!(!pending.matches(&snapshot).await);
            assert!(ExpectedReadback::from_evidence(&proof, true).is_some());

            proof
                .identity_evidence
                .clone_from(&snapshot.identity_evidence);
            let mut operation = SchemaOperation {
                operation_id: lookup.operation_id,
                original_session_id: lookup.session_id,
                profile_revision: 1,
                state: SchemaOperationState::Succeeded as i32,
                steps: vec![crate::proto::services::v1::SchemaStepReceipt {
                    target: Some(target.clone()),
                    state: SchemaStepState::Confirmed as i32,
                    error_code: None,
                }],
                ..Default::default()
            };
            let creation = pending.creation.as_ref().unwrap();
            assert!(creation.proof(&operation, &target).is_none());
            operation.readback.push(proof);
            assert!(creation.proof(&operation, &target).is_none());

            snapshot.creation_evidence = Some("transaction witness".into());
            operation.readback[0]
                .creation_evidence
                .clone_from(&snapshot.creation_evidence);
            let mut different_operation = operation.clone();
            different_operation.operation_id = "different operation".into();
            assert!(creation.proof(&different_operation, &target).is_none());
            let mut different_session = operation.clone();
            different_session.original_session_id = "different session".into();
            assert!(creation.proof(&different_session, &target).is_none());
            pending.expected = creation.proof(&operation, &target);
            assert!(pending.matches(&snapshot).await);

            snapshot.creation_evidence = None;
            assert!(!pending.matches(&snapshot).await);
        }
    }
}
