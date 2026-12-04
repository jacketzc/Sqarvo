//! Preview, confirmation and readback for an individual table draft.

use std::time::{Duration, Instant};

use super::*;
use crate::backend::schema::{self, SettlementError};
use crate::proto::services::v1::{
    PreviewPlanRequest, PreviewPlanResponse, ReadSnapshotResponse, SchemaDraftStep,
    SchemaOperation, SchemaOperationState, SchemaRecoveryEvidence, SchemaStepState,
};
use crate::schema_settlement::{
    busy_dialog, message, operation_feedback, readback_failure, show_current_structure,
};
use crate::table_design::plan::present_plan;
use crate::tabs::schema_commands::target_unavailable;

#[derive(Clone)]
pub(super) struct PendingReadback {
    target: SchemaTarget,
    expected: Option<ExpectedReadback>,
    receipt: Option<SchemaOperation>,
}

#[derive(Clone)]
struct ExpectedReadback {
    fingerprint: String,
    identity_evidence: Option<String>,
}

impl PendingReadback {
    fn matches(&self, snapshot: &ReadSnapshotResponse) -> bool {
        self.expected.as_ref().is_some_and(|proof| {
            snapshot.exists
                && !snapshot.fingerprint.is_empty()
                && snapshot.target.as_ref() == Some(&self.target)
                && snapshot.fingerprint == proof.fingerprint
                && snapshot
                    .native_definition
                    .as_ref()
                    .is_some_and(|ddl| !ddl.is_empty())
                && !snapshot.columns.is_empty()
                && snapshot.identity_evidence == proof.identity_evidence
        })
    }
}

struct ConfirmedPlan {
    session: String,
    deadline: Instant,
    plan: PreviewPlanResponse,
    submission: Submission,
    renewable: bool,
}

fn resource_for_target(profile: &str, target: &SchemaTarget) -> ResourceIdentity {
    ResourceIdentity::new(
        profile,
        &ObjectRef {
            session_id: String::new(),
            catalog: target.catalog.clone(),
            schema: target.schema.clone().unwrap_or_default(),
            name: target.name.clone(),
            kind: ObjectKind::Table as i32,
        },
    )
}

impl TabSet {
    pub(super) fn preview_design(self: &Rc<Self>, tab: &TabHandle) {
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
        let (revision, submission) = match design.page.prepare_submission() {
            Ok(input) => input,
            Err(key) => {
                design
                    .page
                    .set_plan_feedback(Some(l10n::t(key).to_owned()), false, false, false);
                return;
            }
        };
        let save = design.page.requested_save();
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
            design
                .pending_preview
                .replace(Some((revision, submission, save)));
            design.page.set_plan_feedback(
                Some(l10n::t("table_design.plan_working").to_owned()),
                true,
                false,
                false,
            );
            self.request_session(&tab.id);
        } else {
            self.request_design_plan(tab, revision, submission, save, None);
        }
    }

    pub(super) fn request_design_plan(
        self: &Rc<Self>,
        tab: &TabHandle,
        revision: u64,
        submission: Submission,
        save: bool,
        previous: Option<PreviewPlanResponse>,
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
            kind: SchemaObjectKind::Table as i32,
            name: submission.target_name.clone(),
        };
        let set = Rc::downgrade(self);
        let id = tab.id.clone();
        let request_id = design.draft_id.to_string();
        let worker = self.context.worker.clone();
        let profile = resource.profile_id.clone();
        let profile_revision = design.profile_revision;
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
                    if save {
                        let Some(set) = set.upgrade() else {
                            return Err(target_unavailable());
                        };
                        set.prepare_schema_save(&session, &profile, profile_revision, true)
                            .await?;
                    }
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
                    if snapshot.snapshot_id.is_empty() {
                        return Err(l10n::t("table_design.plan_evidence").to_owned());
                    }
                    match &submission.baseline {
                        Some(original)
                            if !snapshot.exists
                                || snapshot.target.as_ref() != Some(&target)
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
                                && plan.steps.len() == 1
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
                        if previous.is_some() {
                            set.present_design_message(&tab, &error);
                        }
                        design
                            .page
                            .set_plan_feedback(Some(error), false, false, false);
                        return;
                    }
                };
                design.page.set_plan_feedback(None, false, false, false);
                let driver = tab.driver();
                let unchanged = previous
                    .as_ref()
                    .is_some_and(|old| old.atomicity == plan.atomicity && old.steps == plan.steps);
                let confirmation = ConfirmedPlan {
                    session,
                    deadline: Instant::now()
                        + Duration::from_secs(u64::from(plan.valid_for_seconds)),
                    plan: plan.clone(),
                    submission,
                    renewable: previous.is_none(),
                };
                if unchanged {
                    set.confirm_design_plan(&tab, confirmation);
                    return;
                }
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
            submission,
            renewable,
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
            self.renew_design_plan(tab, plan, submission, renewable);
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
            let Some(design) = tab.design.as_ref() else {
                return;
            };
            design.applying.set(false);
            match result {
                Ok(operation)
                    if renewable
                        && operation.state == SchemaOperationState::Failed as i32
                        && operation
                            .steps
                            .iter()
                            .all(|step| step.state == SchemaStepState::NotRun as i32)
                        && operation
                            .steps
                            .iter()
                            .any(|step| step.error_code.as_deref() == Some("schema.stale")) =>
                {
                    set.renew_design_plan(&tab, plan, submission, true);
                }
                Ok(operation) => set.finish_design_operation(&tab, &plan, operation),
                Err(SettlementError::NeedsRecovery | SettlementError::Stale) if renewable => {
                    set.renew_design_plan(&tab, plan, submission, true);
                }
                Err(SettlementError::NeedsRecovery | SettlementError::Stale) => {
                    set.renew_design_plan(&tab, plan, submission, false);
                }
                Err(SettlementError::Rejected(message)) => {
                    set.present_design_message(&tab, &message);
                    design
                        .page
                        .set_plan_feedback(Some(message), false, false, false);
                }
                Err(SettlementError::Unresolved(_)) => set.handle_unverified_design(&tab),
            }
        });
    }

    fn renew_design_plan(
        self: &Rc<Self>,
        tab: &TabHandle,
        plan: PreviewPlanResponse,
        submission: Submission,
        renewable: bool,
    ) {
        let Some(design) = tab.design.as_ref() else {
            return;
        };
        if renewable {
            design.page.set_plan_feedback(None, false, false, false);
            self.request_design_plan(tab, plan.revision, submission, true, Some(plan));
        } else {
            let reason = l10n::t("table_design.plan_stale");
            design
                .page
                .set_plan_feedback(Some(reason.to_owned()), false, false, false);
            self.present_design_message(tab, reason);
        }
    }

    fn handle_unverified_design(&self, tab: &TabHandle) {
        if let Some(design) = &tab.design {
            let reason = l10n::t("table_design.save_result_unavailable");
            design
                .page
                .set_plan_feedback(Some(reason.to_owned()), false, true, false);
            if self.current().is_some_and(|current| current.id == tab.id) {
                message(
                    design.page.widget(),
                    l10n::t("table_design.save_blocked"),
                    reason,
                );
            }
        }
    }

    fn finish_design_operation(
        self: &Rc<Self>,
        tab: &TabHandle,
        plan: &PreviewPlanResponse,
        operation: SchemaOperation,
    ) {
        let Some(design) = tab.design.as_ref() else {
            return;
        };
        let state = SchemaOperationState::try_from(operation.state);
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
            self.present_readback_failure(tab, false);
            return;
        };
        let partial = state == Ok(SchemaOperationState::Partial);
        let expected = operation
            .readback
            .iter()
            .find(|item| item.target.as_ref() == Some(&target) && item.exists && !partial)
            .filter(|proof| !proof.fingerprint.is_empty())
            .and_then(|proof| {
                let identity_evidence = proof.identity_evidence.clone().filter(|id| !id.is_empty());
                // A confirmed strict creation can start a new logical design from the
                // current table. An unverified identity never authorizes continuity.
                let fresh_create =
                    matches!(plan.steps.as_slice(), [step] if step.action == "create_table");
                (identity_evidence.is_some() || fresh_create).then(|| ExpectedReadback {
                    fingerprint: proof.fingerprint.clone(),
                    identity_evidence,
                })
            });
        design.pending_readback.replace(Some(PendingReadback {
            target,
            expected,
            receipt: Some(operation.clone()),
        }));
        self.read_committed_design(tab);
    }

    pub(super) fn read_committed_design(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        let Some(expected) = design.pending_readback.borrow().clone() else {
            return;
        };
        if !self.design_owner_current(resource, design) {
            self.set_design_readback_failure(tab);
            return;
        }
        let session = tab.session();
        let profile = resource.profile_id.clone();
        let revision = design.profile_revision;
        Self::set_design_readback_pending(design);
        let set = Rc::downgrade(self);
        let worker = self.context.worker.clone();
        let id = tab.id.clone();
        design.cancel_read();
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                let mut observed = None;
                if let Some(session) = &session
                    && let Ok(Response::Snapshot(snapshot)) = worker
                        .read_schema(Read::Snapshot {
                            tab_id: id.clone(),
                            request: ReadSnapshotRequest {
                                session_id: session.clone(),
                                target: Some(expected.target.clone()),
                            },
                        })
                        .await
                {
                    observed = Some(*snapshot);
                }
                for delay in [250, 750] {
                    if observed
                        .as_ref()
                        .is_some_and(|snapshot| expected.matches(snapshot))
                    {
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
                    if let Ok(snapshot) = owner
                        .read_schema_observation(&profile, revision, expected.target.clone())
                        .await
                    {
                        observed = Some(snapshot);
                        if expected.expected.is_none() {
                            break;
                        }
                    }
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
                if let Some(snapshot) = observed
                    && expected.matches(&snapshot)
                    && set.install_committed_structure(
                        &tab,
                        &resource.profile_id,
                        &expected.target,
                        snapshot,
                    )
                {
                    return;
                }
                if expected
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.state == SchemaOperationState::Partial as i32)
                {
                    let reason = l10n::t("table_design.save_partial");
                    design
                        .page
                        .set_plan_feedback(Some(reason.to_owned()), false, true, true);
                    set.present_design_message(&tab, reason);
                } else {
                    set.set_design_readback_failure(&tab);
                }
            })));
    }

    pub(super) fn retry_design_readback(self: &Rc<Self>, tab: &TabHandle) {
        let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design) else {
            return;
        };
        let Some(expected) = design.pending_readback.borrow().clone() else {
            return;
        };
        if !self.design_owner_current(resource, design) {
            return;
        }
        Self::set_design_readback_pending(design);
        let owner = Rc::downgrade(self);
        let id = tab.id.clone();
        let profile = resource.profile_id.clone();
        let revision = design.profile_revision;
        design.cancel_read();
        design
            .read
            .replace(Some(glib::spawn_future_local(async move {
                let Some(set) = owner.upgrade() else { return };
                let observed = set
                    .read_schema_observation(&profile, revision, expected.target.clone())
                    .await;
                let Some(tab) = set.by_id(&id) else { return };
                let (TabKind::Design { resource, .. }, Some(design)) = (&tab.kind, &tab.design)
                else {
                    return;
                };
                if !set.design_owner_current(resource, design) {
                    return;
                }
                let snapshot = match observed {
                    Ok(snapshot) => snapshot,
                    Err(reason) => {
                        design
                            .page
                            .set_plan_feedback(Some(reason.clone()), false, true, true);
                        set.present_design_message(&tab, &reason);
                        return;
                    }
                };
                if expected.matches(&snapshot)
                    && set.install_committed_structure(
                        &tab,
                        &profile,
                        &expected.target,
                        snapshot.clone(),
                    )
                {
                    return;
                }
                // Observation of a current table does not establish that it is the
                // outcome of a committed create or justify replaying a partial draft.
                design.page.set_plan_feedback(
                    Some(l10n::t("table_design.current_structure_observed").to_owned()),
                    false,
                    true,
                    true,
                );
                if set.current().is_some_and(|current| current.id == tab.id) {
                    show_current_structure(
                        design.page.widget(),
                        &snapshot,
                        tab.driver().as_deref(),
                    );
                }
            })));
    }

    fn install_committed_structure(
        &self,
        tab: &TabHandle,
        profile: &str,
        target: &SchemaTarget,
        snapshot: ReadSnapshotResponse,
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
        design.page.install_readback(Draft::from_snapshot(snapshot));
        design.page.set_plan_feedback(
            Some(l10n::t("table_design.operation_succeeded").to_owned()),
            false,
            false,
            false,
        );
        self.refresh_tab_names();
        self.publish_tab_tooltip(tab);
        self.refresh_current();
        self.refresh_schema_objects(
            profile,
            design.profile_revision,
            std::slice::from_ref(target),
        );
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
        self.present_readback_failure(tab, true);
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

    fn present_readback_failure(self: &Rc<Self>, tab: &TabHandle, can_retry: bool) {
        let Some(design) = tab
            .design
            .as_ref()
            .filter(|_| self.current().is_some_and(|current| current.id == tab.id))
        else {
            return;
        };
        readback_failure(
            design.page.widget(),
            can_retry.then(|| self.design_readback_action(tab)),
        );
    }

    fn design_readback_action(self: &Rc<Self>, tab: &TabHandle) -> impl FnOnce() + 'static {
        let owner = Rc::downgrade(self);
        let id = tab.id.clone();
        move || {
            if let Some(owner) = owner.upgrade()
                && let Some(tab) = owner.current().filter(|tab| tab.id == id)
            {
                owner.retry_design_readback(&tab);
            }
        }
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
                }
            }),
            receipt: None,
        }));
        self.read_committed_design(&tab);
    }
}
