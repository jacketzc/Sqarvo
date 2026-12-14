//! Platform-neutral schema planning, guarded execution, and durable receipts.

#![warn(missing_docs)]

mod journal;
mod validation;
mod view_preview;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_connection::{SchemaLease, SessionHandle};
use sqarvo_driver_api::ddl::{Action, Change};
use sqarvo_driver_api::schema::{
    self, Atomicity, Availability, ConcurrencyProtection, Dependency, Execution, Outcome,
    RecoveryMarker, SchemaKind, SchemaTarget, Snapshot, SnapshotGuard, Step, StepResult, StepState,
};
use sqarvo_local_store::{AppPaths, ConnectionProfile, ProfileStore};
use tokio::sync::Semaphore;
use uuid::Uuid;

use journal::Journal;

const TTL: Duration = Duration::from_secs(300);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const APPLY_WAIT: Duration = Duration::from_secs(30);
const MAX_SNAPSHOTS: usize = 256;
const MAX_PLANS: usize = 64;
const MAX_DRAFTS: usize = 128;
const MAX_STEPS: usize = 8;
const MAX_STEP_INPUT: usize = 32 * 1024;
const MAX_PLAN_BYTES: usize = 128 * 1024;

fn apply_wait() -> Duration {
    // The isolated GTK fixture holds native readback while exercising the
    // production deadline path with the real journal and execution worker.
    #[cfg(debug_assertions)]
    if std::env::var_os("SQARVO_UI_SCOPE").is_some()
        && std::env::var("SQARVO_QA_SCHEMA_EARLY_RECEIPT").as_deref() == Ok("1")
    {
        return Duration::from_millis(200);
    }
    APPLY_WAIT
}

/// Short-lived owned reference to a structure observation.
#[derive(Clone)]
struct SnapshotRef {
    owner: Owner,
    profile: Option<Uuid>,
    expires: Instant,
    target: SchemaTarget,
    guard: SnapshotGuard,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Owner {
    session: String,
    epoch: u64,
}

impl Owner {
    fn new(handle: &SessionHandle, epoch: u64) -> Self {
        Self {
            session: handle.summary().session_id.to_string(),
            epoch,
        }
    }
}

struct Plan {
    id: Uuid,
    operation: Uuid,
    draft: Uuid,
    profile: Uuid,
    revision: u64,
    owner: Owner,
    marker: RecoveryMarker,
    expires: Instant,
    atomicity: Atomicity,
    steps: Vec<Step>,
}

struct DraftRef {
    revision: u64,
    digest: String,
    expires: Instant,
}

#[derive(Default)]
struct Pending {
    snapshots: HashMap<Uuid, SnapshotRef>,
    plans: HashMap<Uuid, Plan>,
    drafts: HashMap<(Owner, Uuid), DraftRef>,
}

impl Pending {
    fn expire(&mut self) {
        let now = Instant::now();
        self.snapshots.retain(|_, item| item.expires > now);
        self.plans.retain(|_, item| item.expires > now);
        self.drafts.retain(|_, item| item.expires > now);
    }
}

/// A typed change against a previously issued snapshot.
pub struct DraftStep {
    /// Server-issued snapshot identifier.
    pub snapshot: Uuid,
    /// Validated logical change.
    pub action: Action,
}

/// One proposed operation before any DDL was dispatched.
pub struct PreviewStep {
    /// Exact script step generated on the backend.
    pub step: Step,
    /// Related objects known in this plan.
    pub dependencies: Vec<Dependency>,
    /// Named invalidation scope.
    pub affected: Vec<SchemaTarget>,
}

/// A read-only plan preview.
pub struct Preview {
    /// Opaque plan identifier.
    pub id: Uuid,
    /// Opaque durable operation identifier for a subsequent execution.
    pub operation: Uuid,
    /// Explicit draft revision bound to the plan.
    pub revision: u64,
    /// Plan lifetime in seconds.
    pub valid_for_seconds: u32,
    /// Server transaction semantics.
    pub atomicity: Atomicity,
    /// Steps in execution order.
    pub steps: Vec<PreviewStep>,
}

/// Durable operation state.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationState {
    /// Server owns the operation and has not settled it.
    Running,
    /// All required engine effects confirmed.
    Succeeded,
    /// All effects known absent or rolled back.
    Failed,
    /// Some earlier effects confirmed before a definite rejection.
    Partial,
    /// Incomplete or lost engine acknowledgment.
    Unknown,
}

/// Ordered per-step durable evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    /// This step's target.
    pub target: SchemaTarget,
    /// Effect reported by the engine.
    pub state: StepState,
    /// Sanitized stable error code.
    pub error: Option<String>,
}

/// Structure observation captured after dispatch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Driver-verified object identity.
    pub target: SchemaTarget,
    /// Whether it currently exists.
    pub exists: bool,
    /// Structure fingerprint of that observation.
    pub fingerprint: String,
    /// Opaque observation for a driver that can prove physical object continuity.
    #[serde(default)]
    pub identity_evidence: Option<String>,
    /// Strict-create evidence whose continuity the native session verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_evidence: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Resolved {
    evidence_digest: String,
    confirmed_at: u64,
    #[serde(default)]
    automatic: bool,
}

/// Durable operation summary. SQL and draft values are intentionally excluded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    /// Opaque server-issued operation identifier.
    pub id: Uuid,
    plan: Uuid,
    draft_revision: u64,
    /// Original application session ID.
    pub session: String,
    /// Saved profile identifier.
    pub profile: Uuid,
    /// Profile revision at dispatch.
    pub profile_revision: u64,
    driver: String,
    marker: RecoveryMarker,
    /// Overall database settlement.
    pub state: OperationState,
    /// Ordered execution evidence.
    pub steps: Vec<Receipt>,
    /// Targets to refresh on confirmed, partial, or unknown effects.
    pub affected: Vec<SchemaTarget>,
    /// Confirmed observations after execution.
    pub readback: Vec<Evidence>,
    resolved: Option<Resolved>,
}

impl Operation {
    /// Whether an older version recorded a legacy review.
    pub fn recovery_confirmed(&self) -> bool {
        self.resolved.is_some()
    }

    fn unsettled(&self) -> bool {
        self.resolved.is_none()
            && matches!(
                self.state,
                OperationState::Running | OperationState::Unknown
            )
    }
}

/// Independent GUI plan engine. Existing MCP authorization and ledger are separate.
#[derive(Clone)]
pub struct Engine {
    pending: Arc<Mutex<Pending>>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    view_previews: view_preview::Registry,
    persistent: Option<(ProfileStore, Journal)>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            pending: Arc::new(Mutex::new(Pending::default())),
            reads: Arc::new(Semaphore::new(4)),
            writes: Arc::new(Semaphore::new(2)),
            view_previews: view_preview::Registry::default(),
            persistent: None,
        }
    }
}

impl Engine {
    /// Configure the durable GUI profile and operation stores.
    pub fn with_storage(&mut self, profiles: ProfileStore, paths: &AppPaths) {
        self.persistent = Some((profiles, Journal::new(paths.data_dir())));
    }

    fn persistence(&self) -> Result<&(ProfileStore, Journal)> {
        self.persistent
            .as_ref()
            .ok_or_else(|| blocked("Durable structure storage is unavailable"))
    }

    fn pending(&self) -> Result<std::sync::MutexGuard<'_, Pending>> {
        self.pending
            .lock()
            .map_err(|_| Error::internal("Structure request state is unavailable"))
    }

    /// Read a bounded observation and retain its server-side evidence.
    pub async fn read(
        &self,
        handle: &SessionHandle,
        target: SchemaTarget,
    ) -> Result<(Uuid, Snapshot, String)> {
        let _permit = self.reads.try_acquire().map_err(|_| limit())?;
        validation::target(&target)?;
        let (mut snapshot, epoch) = bounded(handle.schema_snapshot(target)).await?;
        let guard = snapshot.guard()?;
        let id = Uuid::new_v4();
        if handle.schema_binding().is_none() {
            snapshot.actions.values_mut().for_each(|value| {
                if *value == Availability::Available {
                    *value = Availability::PermissionDenied;
                }
            });
        }
        let mut pending = self.pending()?;
        pending.expire();
        if pending.snapshots.len() >= MAX_SNAPSHOTS {
            return Err(limit());
        }
        pending.snapshots.insert(
            id,
            SnapshotRef {
                owner: Owner::new(handle, epoch),
                profile: handle
                    .schema_binding()
                    .map(|binding| binding.profile().profile_id),
                expires: Instant::now() + TTL,
                target: snapshot.target.clone(),
                guard: guard.clone(),
            },
        );
        Ok((id, snapshot, guard.fingerprint))
    }

    /// Re-read all referenced structures and compile an immutable plan.
    pub async fn preview(
        &self,
        handle: &SessionHandle,
        draft: Uuid,
        revision: u64,
        inputs: Vec<DraftStep>,
    ) -> Result<Preview> {
        let _permit = self.reads.try_acquire().map_err(|_| limit())?;
        if revision == 0 || draft.is_nil() || inputs.is_empty() {
            return Err(blocked(
                "A draft, positive revision and at least one step are required",
            ));
        }
        if inputs.len() > MAX_STEPS {
            return Err(limit());
        }
        let binding = handle
            .schema_binding()
            .ok_or_else(|| blocked("A verified structure session is required"))?;
        let owner = Owner::new(handle, binding.epoch());
        let (profiles, _) = self.persistence()?;
        verify_profile(profiles, binding.profile()).await?;
        let refs = {
            let mut pending = self.pending()?;
            pending.expire();
            inputs
                .iter()
                .map(|step| {
                    pending
                        .snapshots
                        .get(&step.snapshot)
                        .filter(|baseline| baseline.owner == owner)
                        .cloned()
                        .ok_or_else(schema::stale)
                })
                .collect::<Result<Vec<_>>>()?
        };
        let (marker, atomicity, steps) =
            bounded(compile_plan(handle, &owner, refs, inputs)).await?;
        let preview = Preview {
            id: Uuid::new_v4(),
            operation: Uuid::new_v4(),
            revision,
            valid_for_seconds: u32::try_from(TTL.as_secs()).unwrap_or(u32::MAX),
            atomicity,
            steps,
        };
        let mut pending = self.pending()?;
        pending.expire();
        let key = (owner.clone(), draft);
        let digest = draft_digest(&preview.steps)?;
        if let Some(current) = pending.drafts.get(&key) {
            if current.revision > revision
                || (current.revision == revision && current.digest != digest)
            {
                return Err(schema::stale());
            }
        } else if pending.drafts.len() >= MAX_DRAFTS {
            return Err(limit());
        }
        let has_old = pending
            .plans
            .values()
            .any(|plan| plan.owner == owner && plan.draft == draft);
        if !has_old && pending.plans.len() >= MAX_PLANS {
            return Err(limit());
        }
        pending
            .plans
            .retain(|_, plan| plan.owner != owner || plan.draft != draft);
        pending.drafts.insert(
            key,
            DraftRef {
                revision,
                digest,
                expires: Instant::now() + TTL,
            },
        );
        pending.plans.insert(
            preview.id,
            Plan {
                id: preview.id,
                operation: preview.operation,
                draft,
                revision,
                owner,
                marker,
                profile: binding.profile().profile_id,
                expires: Instant::now() + TTL,
                atomicity,
                steps: preview.steps.iter().map(|step| step.step.clone()).collect(),
            },
        );
        Ok(preview)
    }

    /// Consume a plan once and let an independent worker retain actual settlement ownership.
    pub async fn apply(
        &self,
        handle: SessionHandle,
        plan_id: Uuid,
        operation_id: Uuid,
        revision: u64,
    ) -> Result<Operation> {
        let (_, journal) = self.persistence()?;
        let session = handle.summary().session_id.to_string();
        if let Some(record) = journal.get(operation_id).await? {
            if record.session != session
                || record.plan != plan_id
                || record.draft_revision != revision
            {
                return Err(schema::stale());
            }
            return journal.observe(record).await;
        }
        let permit = Arc::clone(&self.writes)
            .try_acquire_owned()
            .map_err(|_| limit())?;
        let binding = handle
            .schema_binding()
            .ok_or_else(|| blocked("A verified structure session is required"))?;
        let owner = Owner::new(&handle, binding.epoch());
        let plan = {
            let mut pending = self.pending()?;
            pending.expire();
            let entry = pending.plans.get(&plan_id).filter(|plan| {
                plan.owner == owner
                    && plan.id == plan_id
                    && plan.operation == operation_id
                    && plan.revision == revision
            });
            if entry.is_none() {
                return Err(schema::stale());
            }
            pending.plans.remove(&plan_id).ok_or_else(schema::stale)?
        };
        let engine = self.clone();
        let mut worker = tokio::spawn(async move {
            let _permit = permit;
            engine.run(&handle, plan).await
        });
        match tokio::time::timeout(apply_wait(), &mut worker).await {
            Ok(result) => result
                .map_err(|_| Error::internal("The operation worker did not return a receipt"))?,
            Err(_) => journal.get(operation_id).await?.ok_or_else(|| {
                Error::new(
                    ErrorCode::SCHEMA_BLOCKED,
                    ErrorCategory::Timeout,
                    "The operation receipt is not yet available",
                )
            }),
        }
    }

    async fn run(&self, handle: &SessionHandle, plan: Plan) -> Result<Operation> {
        let (profiles, journal) = self.persistence()?;
        let binding = handle.schema_binding().ok_or_else(schema::stale)?;
        let profile = binding.profile();
        let driver = handle.summary().driver_id.as_str().to_owned();
        let _ownership = journal.ownership(driver.clone()).await?;
        let lease = bounded(handle.schema_lease(Some(plan.owner.epoch))).await?;
        if Instant::now() >= plan.expires || bounded(lease.recovery_marker()).await? != plan.marker
        {
            return Err(schema::stale());
        }
        verify_profile(profiles, profile).await?;
        if self
            .pending()?
            .drafts
            .get(&(plan.owner.clone(), plan.draft))
            .is_none_or(|draft| draft.revision != plan.revision)
        {
            return Err(schema::stale());
        }
        let mut operation = Operation {
            id: plan.operation,
            plan: plan.id,
            draft_revision: plan.revision,
            session: plan.owner.session,
            profile: profile.profile_id,
            profile_revision: profile.revision,
            driver,
            marker: plan.marker,
            state: OperationState::Running,
            steps: plan
                .steps
                .iter()
                .map(|step| Receipt {
                    target: step.target.clone(),
                    state: StepState::NotRun,
                    error: None,
                })
                .collect(),
            affected: plan.steps.iter().flat_map(affected).collect(),
            readback: Vec::new(),
            resolved: None,
        };
        journal.reserve(operation.clone()).await?;

        let readback_check = ReadbackCheck::for_plan(&plan.steps);
        match plan.atomicity {
            Atomicity::Transactional => {
                run_batch(
                    journal,
                    profiles,
                    profile,
                    &lease,
                    &mut operation,
                    0,
                    plan.steps,
                )
                .await?;
            }
            Atomicity::ImplicitCommit => {
                for (index, step) in plan.steps.into_iter().enumerate() {
                    run_batch(
                        journal,
                        profiles,
                        profile,
                        &lease,
                        &mut operation,
                        index,
                        vec![step],
                    )
                    .await?;
                    if operation.state != OperationState::Succeeded {
                        break;
                    }
                }
            }
        }
        if operation.state != OperationState::Failed {
            self.invalidate(&operation)?;
        }
        let checks = match operation.state {
            OperationState::Succeeded => Some(readback_check),
            OperationState::Partial => Some(
                operation
                    .affected
                    .iter()
                    .cloned()
                    .map(|target| (target, ReadbackCheck::Current))
                    .collect(),
            ),
            _ => None,
        };
        if let Some(checks) = checks {
            // Settlement was already persisted. These observations cannot
            // change the receipt or dispatch the statement again.
            operation.readback = bounded(readback_with_retry(&lease, &checks))
                .await
                .unwrap_or_default();
        }
        journal.store(operation.clone()).await?;
        Ok(operation)
    }

    /// Query by original ownership or a verified current session for the same profile and database.
    pub async fn get(
        &self,
        session: &str,
        profile_session: Option<&SessionHandle>,
        id: Uuid,
    ) -> Result<Operation> {
        let (_, journal) = self.persistence()?;
        let record = journal.get(id).await?.ok_or_else(missing)?;
        if record.session != session {
            let handle = profile_session.ok_or_else(missing)?;
            let (profile, marker) = self.recovery_owner(handle).await?;
            if record.profile != profile || record.marker.scope != marker.scope {
                return Err(missing());
            }
        }
        journal.observe(record).await
    }

    /// Discover unsettled operations for the current validated profile and database.
    pub async fn unsettled(&self, handle: &SessionHandle) -> Result<Vec<Operation>> {
        let (profile, marker) = self.recovery_owner(handle).await?;
        let (_, journal) = self.persistence()?;
        let mut records = Vec::new();
        for record in journal
            .pending(handle.summary().driver_id.as_str().to_owned())
            .await?
        {
            if record.profile == profile && record.marker.scope == marker.scope {
                records.push(journal.observe(record).await?);
            }
        }
        Ok(records)
    }

    async fn recovery_owner(&self, handle: &SessionHandle) -> Result<(Uuid, RecoveryMarker)> {
        let verified = handle.schema_binding().ok_or_else(missing)?.profile();
        let (profiles, _) = self.persistence()?;
        verify_profile(profiles, verified).await?;
        let lease = bounded(handle.schema_lease(None)).await?;
        let marker = bounded(lease.recovery_marker()).await?;
        Ok((verified.profile_id, marker))
    }

    /// Validate the original session for the legacy no-op `PrepareSave` RPC.
    pub async fn validate_save_session(&self, handle: &SessionHandle) -> Result<()> {
        let profile = handle.schema_binding().ok_or_else(missing)?.profile();
        verify_profile(&self.persistence()?.0, profile).await
    }

    fn invalidate(&self, operation: &Operation) -> Result<()> {
        let mut pending = self.pending()?;
        pending.snapshots.retain(|_, reference| {
            reference.profile != Some(operation.profile)
                || !operation.affected.contains(&reference.target)
        });
        pending.plans.retain(|_, plan| {
            (plan.profile != operation.profile && plan.marker.scope != operation.marker.scope)
                || !plan.steps.iter().any(|step| {
                    operation.affected.contains(&step.target)
                        && !step.change.action().is_strict_create()
                })
        });
        Ok(())
    }
}

async fn verify_profile(profiles: &ProfileStore, expected: &ConnectionProfile) -> Result<()> {
    let store = profiles.clone();
    let id = expected.profile_id;
    let current = tokio::task::spawn_blocking(move || store.get(id))
        .await
        .map_err(|_| blocked("Could not verify the saved profile"))??;
    if current.revision != expected.revision || current.params != expected.params {
        return Err(schema::stale());
    }
    Ok(())
}

async fn lock_profile(
    profiles: &ProfileStore,
    expected: &ConnectionProfile,
) -> Result<impl Send + use<>> {
    let store = profiles.clone();
    let id = expected.profile_id;
    let revision = expected.revision;
    let params = expected.params.clone();
    tokio::task::spawn_blocking(move || {
        let (snapshot, guard) = store.locked_snapshot()?;
        if !snapshot.profiles.iter().any(|profile| {
            profile.profile_id == id && profile.revision == revision && profile.params == params
        }) {
            return Err(schema::stale());
        }
        Ok(guard)
    })
    .await
    .map_err(|_| blocked("Could not lock the saved profile revision"))?
}

async fn compile_plan(
    handle: &SessionHandle,
    owner: &Owner,
    refs: Vec<SnapshotRef>,
    inputs: Vec<DraftStep>,
) -> Result<(RecoveryMarker, Atomicity, Vec<PreviewStep>)> {
    let lease = handle.schema_lease(Some(owner.epoch)).await?;
    let marker = lease.recovery_marker().await?;
    let exact_identifiers = handle
        .ddl_syntax()
        .is_some_and(|syntax| syntax.grammar.exact_identifiers());
    let mut atomicity = None;
    let mut steps = Vec::with_capacity(refs.len());
    let mut seen = HashSet::new();
    let mut input_bytes = 0;
    let mut sql_bytes = 0;
    let mut evidence_bytes = 0;
    for (base, draft) in refs.into_iter().zip(inputs) {
        let encoded =
            serde_json::to_vec(&draft.action).map_err(|_| blocked("Invalid draft encoding"))?;
        input_bytes += encoded.len();
        if encoded.len() > MAX_STEP_INPUT || input_bytes > MAX_PLAN_BYTES {
            return Err(limit());
        }
        if !seen.insert(independent_target_key(&base.target, exact_identifiers)) {
            return Err(blocked(
                "This stage accepts independent targets in multi-step plans",
            ));
        }
        validation::action(&draft.action, exact_identifiers)?;
        let live = lease.snapshot(base.target.clone()).await?;
        if live.exists && draft.action.is_strict_create() {
            return Err(schema::name_conflict());
        }
        if live.target != base.target || live.guard()? != base.guard {
            return Err(schema::stale());
        }
        check_action(&live, &draft.action)?;
        let change = Change::for_target(&live.target, draft.action);
        let inspection = lease.inspect(change.clone()).await?;
        let policy = inspection.policy;
        if policy.protection == ConcurrencyProtection::Unsupported {
            return Err(schema::unsupported());
        }
        if atomicity
            .replace(policy.atomicity)
            .is_some_and(|mode| mode != policy.atomicity)
        {
            return Err(blocked(
                "The plan mixes incompatible transaction boundaries",
            ));
        }
        let sql = lease
            .compile(&change, &live, &inspection)
            .map_err(plan_error)?
            .sql;
        sql_bytes += sql.len();
        if sql_bytes > MAX_PLAN_BYTES {
            return Err(limit());
        }
        let step = Step {
            target: live.target,
            guard: base.guard,
            policy,
            change,
            sql,
        };
        let affected = affected(&step);
        evidence_bytes += serde_json::to_vec(&live.dependencies)
            .map_err(|_| blocked("Invalid dependency encoding"))?
            .len();
        if evidence_bytes > schema::MAX_SNAPSHOT_BYTES {
            return Err(limit());
        }
        steps.push(PreviewStep {
            step,
            dependencies: live.dependencies,
            affected,
        });
    }
    check_batch_shape(&steps)?;
    Ok((marker, atomicity.ok_or_else(schema::unsupported)?, steps))
}

fn independent_target_key(
    target: &SchemaTarget,
    exact_identifiers: bool,
) -> (String, Option<String>, String) {
    (
        validation::identifier_key(&target.catalog, exact_identifiers),
        target.schema.clone(),
        validation::identifier_key(&target.name, exact_identifiers),
    )
}

fn check_action(snapshot: &Snapshot, action: &Action) -> Result<()> {
    if (snapshot.target.kind == SchemaKind::View) != action.is_view() {
        return Err(schema::unsupported());
    }
    match snapshot.actions.get(action.operation()) {
        Some(Availability::Available)
            if matches!(action, Action::RenameTable { .. })
                && snapshot.object_identity.is_none() =>
        {
            Err(blocked(
                "The original physical table identity could not be verified",
            ))
        }
        Some(Availability::Available) => Ok(()),
        Some(Availability::PermissionDenied) => Err(Error::new(
            ErrorCode::SCHEMA_BLOCKED,
            ErrorCategory::PermissionDenied,
            "The session cannot perform this structure action",
        )),
        Some(Availability::Unknown) => Err(blocked(
            "Necessary structure or dependency evidence is missing",
        )),
        Some(Availability::NotImplemented) => Err(Error::unsupported(
            ErrorCode::SCHEMA_NOT_IMPLEMENTED,
            "This structure action is not implemented for the selected driver",
        )),
        _ => Err(schema::unsupported()),
    }
}

fn check_batch_shape(steps: &[PreviewStep]) -> Result<()> {
    let [first, rest @ ..] = steps else {
        return Ok(());
    };
    if rest.is_empty() {
        return Ok(());
    }
    if steps.iter().any(|step| step.step.change.action().is_view())
        && (!steps
            .iter()
            .all(|step| matches!(step.step.change.action(), Action::DropView))
            || rest.iter().any(|step| {
                step.step.target.catalog != first.step.target.catalog
                    || step.step.target.schema != first.step.target.schema
            }))
    {
        return Err(blocked(
            "A view batch may only drop views in one exact namespace",
        ));
    }
    if steps
        .iter()
        .any(|step| matches!(step.step.change.action(), Action::RenameTable { .. }))
    {
        return Err(blocked("A table rename requires its own plan"));
    }
    let is_drop =
        |step: &PreviewStep| matches!(step.step.change.action(), Action::DropTable { .. });
    if steps.iter().any(is_drop) {
        if !steps.iter().all(is_drop) {
            return Err(blocked("A table drop batch can only contain table drops"));
        }
        if rest.iter().any(|step| {
            step.step.target.catalog != first.step.target.catalog
                || step.step.target.schema != first.step.target.schema
        }) {
            return Err(blocked("A table drop batch must have one exact namespace"));
        }
    }
    Ok(())
}

fn draft_digest(steps: &[PreviewStep]) -> Result<String> {
    let description = steps
        .iter()
        .map(|preview| (&preview.step.guard, &preview.step.change))
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&description)
        .map_err(|_| blocked("Could not encode the draft revision"))?;
    Ok(schema::hash(&bytes))
}

fn plan_error(error: Error) -> Error {
    if error.code() == ErrorCode::MCP_INVALID_ARGUMENT {
        return Error::new(
            ErrorCode::SCHEMA_BLOCKED,
            error.category(),
            error.message().to_owned(),
        );
    }
    error
}

fn affected(step: &Step) -> Vec<SchemaTarget> {
    let mut targets = vec![step.target.clone()];
    if let Action::RenameTable { new_table } = step.change.action() {
        targets.push(SchemaTarget {
            name: new_table.clone(),
            ..step.target.clone()
        });
    }
    targets
}

async fn run_batch(
    journal: &Journal,
    profiles: &ProfileStore,
    profile: &ConnectionProfile,
    lease: &SchemaLease<'_>,
    operation: &mut Operation,
    from: usize,
    steps: Vec<Step>,
) -> Result<()> {
    let count = steps.len();
    let end = from + count;
    let previously_confirmed = operation.steps[..from]
        .iter()
        .any(|step| step.state == StepState::Confirmed);
    operation.state = OperationState::Running;
    for receipt in &mut operation.steps[from..end] {
        receipt.state = StepState::Unconfirmed;
    }
    journal.store(operation.clone()).await?;

    let profile_guard = match lock_profile(profiles, profile).await {
        Ok(guard) => guard,
        Err(error) => {
            for receipt in &mut operation.steps[from..end] {
                receipt.state = StepState::NotRun;
            }
            operation.steps[from].error = Some(error.code().as_str().to_owned());
            operation.state = if previously_confirmed {
                OperationState::Partial
            } else {
                OperationState::Failed
            };
            return journal.store(operation.clone()).await;
        }
    };
    let result = lease.apply(steps, operation.marker.clone()).await;
    drop(profile_guard);
    match result {
        Ok(Execution { outcome, steps }) if steps.len() == count => {
            for (receipt, StepResult { state, error }) in
                operation.steps[from..end].iter_mut().zip(steps)
            {
                receipt.state = state;
                receipt.error = error;
            }
            operation.state = match outcome {
                Outcome::Succeeded => OperationState::Succeeded,
                Outcome::Failed if previously_confirmed => OperationState::Partial,
                Outcome::Failed => OperationState::Failed,
                Outcome::Partial => OperationState::Partial,
                Outcome::Unknown => OperationState::Unknown,
            };
        }
        Ok(_) => operation.state = OperationState::Unknown,
        Err(error) => {
            for receipt in &mut operation.steps[from..end] {
                receipt.state = StepState::NotRun;
            }
            operation.steps[from].error = Some(error.code().as_str().to_owned());
            operation.state = if previously_confirmed {
                OperationState::Partial
            } else {
                OperationState::Failed
            };
        }
    }
    // An intermediate receipt leaves the executing plan in progress.
    let mut persisted = operation.clone();
    if operation.state == OperationState::Succeeded && end < operation.steps.len() {
        persisted.state = OperationState::Running;
    }
    journal.store(persisted).await
}

enum ReadbackCheck {
    Current,
    NativeCreation,
    Created {
        fields: Vec<(String, bool)>,
        primary_key: Vec<String>,
    },
    RenameSource,
    RenameDestination(SnapshotGuard),
    CreatedView,
    AlteredView {
        sequence: Option<u32>,
    },
}

impl ReadbackCheck {
    fn for_plan(steps: &[Step]) -> Vec<(SchemaTarget, Self)> {
        let mut checks = Vec::with_capacity(steps.len());
        for step in steps {
            match step.change.action() {
                Action::RenameTable { .. } => {
                    checks.extend(affected(step).into_iter().zip([
                        Self::RenameSource,
                        Self::RenameDestination(step.guard.clone()),
                    ]));
                }
                _ => checks.push((step.target.clone(), Self::for_step(step, steps.len() == 1))),
            }
        }
        checks
    }

    fn for_step(step: &Step, single: bool) -> Self {
        if step.guard.catalog_sequence.is_some() && step.change.action().is_strict_create() {
            return Self::NativeCreation;
        }
        match step.change.action() {
            Action::CreateView { .. } => Self::CreatedView,
            Action::AlterView { .. } => Self::AlteredView {
                sequence: step
                    .guard
                    .catalog_sequence
                    .map(|sequence| sequence.wrapping_add(2)),
            },
            Action::CreateTable {
                columns,
                primary_key,
                ..
            } if single => Self::Created {
                fields: columns
                    .iter()
                    .map(|field| (field.name.clone(), field.nullable))
                    .collect(),
                primary_key: primary_key.clone(),
            },
            _ => Self::Current,
        }
    }
}

async fn readback(
    lease: &SchemaLease<'_>,
    checks: &[(SchemaTarget, ReadbackCheck)],
) -> Result<Vec<Evidence>> {
    let mut evidence = Vec::with_capacity(checks.len());
    for (target, check) in checks {
        let snapshot = lease.snapshot(target.clone()).await?;
        if matches!(
            check,
            ReadbackCheck::NativeCreation
                | ReadbackCheck::Created { .. }
                | ReadbackCheck::CreatedView
                | ReadbackCheck::AlteredView { .. }
        ) && snapshot.exists
            && (snapshot.native_definition.is_none()
                || snapshot.coverage.get("native_definition") != Some(&Availability::Available)
                || snapshot.columns.is_empty())
        {
            return Err(blocked(
                "Complete native structure could not be verified on readback",
            ));
        }
        if matches!(check, ReadbackCheck::NativeCreation)
            && (!snapshot.exists
                || snapshot.target != *target
                || snapshot.creation_evidence.is_none()
                || (target.kind == SchemaKind::View && snapshot.view_query.is_none()))
        {
            return Err(schema::stale());
        }
        if matches!(check, ReadbackCheck::CreatedView)
            && (!snapshot.exists
                || snapshot.target != *target
                || snapshot.view_query.is_none()
                || snapshot.options.get("security_type").map(String::as_str) != Some("INVOKER"))
        {
            return Err(schema::stale());
        }
        if let ReadbackCheck::AlteredView { sequence } = check
            && (!snapshot.exists
                || snapshot.target != *target
                || snapshot.view_query.is_none()
                || snapshot.revision_identity.is_none()
                || sequence.is_some_and(|sequence| snapshot.catalog_sequence != Some(sequence)))
        {
            return Err(schema::stale());
        }
        if matches!(check, ReadbackCheck::RenameSource) && snapshot.exists {
            return Err(schema::stale());
        }
        if let ReadbackCheck::RenameDestination(source) = check
            && (!snapshot.exists
                || snapshot.object_identity.is_none()
                || snapshot.object_identity != source.object_identity
                || snapshot.catalog_sequence
                    != source
                        .catalog_sequence
                        .map(|sequence| sequence.wrapping_add(1)))
        {
            return Err(schema::stale());
        }
        if let ReadbackCheck::Created {
            fields,
            primary_key,
        } = check
            && (!snapshot.exists
                || (snapshot.object_identity.is_none()
                    && (&snapshot.primary_key != primary_key
                        || !snapshot
                            .columns
                            .iter()
                            .map(|field| (&field.name, field.nullable))
                            .eq(fields
                                .iter()
                                .map(|(name, nullable)| (name, Some(*nullable)))))))
        {
            return Err(schema::stale());
        }
        let identity_evidence = snapshot.identity_evidence();
        let creation_evidence = if matches!(check, ReadbackCheck::NativeCreation) {
            snapshot.creation_evidence.clone()
        } else {
            None
        };
        evidence.push(Evidence {
            fingerprint: snapshot.guard()?.fingerprint,
            target: snapshot.target,
            exists: snapshot.exists,
            identity_evidence,
            creation_evidence,
        });
    }
    Ok(evidence)
}

async fn readback_with_retry(
    lease: &SchemaLease<'_>,
    checks: &[(SchemaTarget, ReadbackCheck)],
) -> Result<Vec<Evidence>> {
    let mut result = readback(lease, checks).await;
    for delay in [100, 250] {
        if result.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(delay)).await;
        result = readback(lease, checks).await;
    }
    result
}

async fn bounded<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(READ_TIMEOUT, future)
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::SCHEMA_BLOCKED,
                ErrorCategory::Timeout,
                "The structure observation timed out",
            )
        })?
}

fn blocked(message: &'static str) -> Error {
    Error::failed_precondition(ErrorCode::SCHEMA_BLOCKED, message)
}

fn limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::SCHEMA_LIMIT,
        "The structure request exceeds the configured budget",
    )
}

fn missing() -> Error {
    Error::not_found(
        ErrorCode::SCHEMA_BLOCKED,
        "The structure operation is unavailable to this session",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_driver_api::ddl::{Column, ColumnType, Grammar};

    #[test]
    fn ddl_grammar_selects_identifier_comparison_for_targets_columns_and_keys() {
        let items = SchemaTarget {
            catalog: "db".into(),
            schema: Some("app".into()),
            name: "items".into(),
            kind: SchemaKind::Table,
        };
        let different_case = SchemaTarget {
            name: "Items".into(),
            ..items.clone()
        };
        let rename = Action::RenameColumn {
            column_name: "id".into(),
            new_name: "ID".into(),
        };
        let columns = ["id", "ID"].map(|name| Column {
            name: name.into(),
            kind: ColumnType::Integer,
            nullable: false,
            default: None,
            identity: false,
        });
        let key = vec!["id".into(), "ID".into()];
        let create = Action::CreateTable {
            columns: columns.into(),
            primary_key: key.clone(),
            unique_constraints: vec![],
            if_not_exists: false,
        };
        let index = Action::CreateIndex {
            index: "idx".into(),
            columns: key,
            unique: false,
        };

        for (grammar, allow_case_distinct) in [
            (Grammar::PostgreSql, true),
            (Grammar::Sqlite, false),
            (Grammar::MySql, false),
        ] {
            let exact = grammar.exact_identifiers();
            let mut seen = HashSet::from([independent_target_key(&items, exact)]);
            assert_eq!(
                seen.insert(independent_target_key(&different_case, exact)),
                allow_case_distinct
            );
            assert!(!seen.insert(independent_target_key(&items, exact)));
            for action in [&rename, &create, &index] {
                assert_eq!(
                    validation::action(action, exact).is_ok(),
                    allow_case_distinct
                );
            }
        }
        let duplicate = Action::CreateIndex {
            index: "idx".into(),
            columns: vec!["id".into(), "id".into()],
            unique: false,
        };
        assert!(validation::action(&duplicate, Grammar::PostgreSql.exact_identifiers()).is_err());
    }

    #[test]
    fn scoped_actions_keep_namespace_in_affected_targets_and_batch_checks() {
        let preview = |schema: &str, name: &str, action: Action| {
            let target = SchemaTarget {
                catalog: "app".into(),
                schema: Some(schema.into()),
                name: name.into(),
                kind: if action.is_view() {
                    SchemaKind::View
                } else {
                    SchemaKind::Table
                },
            };
            let guard = Snapshot::new(target.clone(), true).guard().unwrap();
            let step = Step {
                change: Change::for_target(&target, action),
                target,
                guard,
                policy: schema::ExecutionPolicy {
                    atomicity: Atomicity::Transactional,
                    protection: ConcurrencyProtection::Transaction,
                },
                sql: String::new(),
            };
            PreviewStep {
                affected: affected(&step),
                step,
                dependencies: Vec::new(),
            }
        };

        let rename = preview(
            "sales",
            "items",
            Action::RenameTable {
                new_table: "products".into(),
            },
        );
        let [source, destination] = rename.affected.as_slice() else {
            panic!("rename must include both targets");
        };
        assert_eq!(source.name, "items");
        assert_eq!(destination.name, "products");
        assert_eq!(source.catalog, destination.catalog);
        assert_eq!(source.schema, destination.schema);
        let a = preview("sales", "active", Action::DropView);
        let b = preview("archive", "active", Action::DropView);
        let c = preview("sales", "other", Action::DropView);
        assert!(check_batch_shape(&[a, c]).is_ok());
        assert!(check_batch_shape(&[b, preview("sales", "active", Action::DropView)]).is_err());
    }

    #[test]
    fn expired_plans_and_snapshots_leave_the_current_draft_revision() {
        let mut pending = Pending::default();
        let plan = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let snapshot = Uuid::new_v4();
        let draft = Uuid::new_v4();
        let profile = Uuid::new_v4();
        let owner = Owner {
            session: Uuid::new_v4().to_string(),
            epoch: 1,
        };
        let expires = Instant::now();
        pending.plans.insert(
            plan,
            Plan {
                id: plan,
                operation,
                draft,
                profile,
                revision: 1,
                owner: owner.clone(),
                expires,
                marker: RecoveryMarker {
                    scope: "fixture".to_owned(),
                    worker: "1".to_owned(),
                },
                atomicity: Atomicity::Transactional,
                steps: Vec::new(),
            },
        );
        pending.snapshots.insert(
            snapshot,
            SnapshotRef {
                profile: Some(profile),
                owner: owner.clone(),
                expires,
                target: SchemaTarget {
                    catalog: "main".to_owned(),
                    schema: None,
                    kind: SchemaKind::Table,
                    name: "fixture".to_owned(),
                },
                guard: SnapshotGuard {
                    fingerprint: "fixture".to_owned(),
                    concurrency: None,
                    object_identity: None,
                    catalog_sequence: None,
                },
            },
        );
        // Consuming or expiring a plan leaves the latest accepted draft revision
        // available for comparison until its own lifetime expires.
        pending.drafts.insert(
            (owner, draft),
            DraftRef {
                revision: 2,
                digest: "fixture".to_owned(),
                expires: Instant::now() + TTL,
            },
        );
        pending.expire();
        assert_eq!(pending.plans.len(), 0);
        assert_eq!(pending.snapshots.len(), 0);
        assert_eq!(pending.drafts.len(), 1);
    }
}
