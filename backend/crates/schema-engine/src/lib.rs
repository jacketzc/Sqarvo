//! Platform-neutral schema planning, guarded execution, and durable recovery.

#![warn(missing_docs)]

mod journal;
mod validation;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_connection::{SchemaLease, SessionHandle};
use sqarvo_driver_api::ddl::{Action, Change, compiler};
use sqarvo_driver_api::schema::{
    self, Atomicity, Availability, Dependency, Execution, Outcome, RecoveryMarker, SchemaKind,
    SchemaTarget, Snapshot, SnapshotGuard, Step, StepResult, StepState,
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
const MAX_UNSETTLED: i64 = 64;
const MAX_STEPS: usize = 8;
const MAX_STEP_INPUT: usize = 32 * 1024;
const MAX_PLAN_BYTES: usize = 128 * 1024;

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

struct RecoveryRef {
    id: Uuid,
    owner: Owner,
    expires: Instant,
    evidence: String,
}

#[derive(Default)]
struct Pending {
    snapshots: HashMap<Uuid, SnapshotRef>,
    plans: HashMap<Uuid, Plan>,
    drafts: HashMap<(Owner, Uuid), DraftRef>,
    recovery: HashMap<Uuid, RecoveryRef>,
}

impl Pending {
    fn expire(&mut self) {
        let now = Instant::now();
        self.snapshots.retain(|_, item| item.expires > now);
        self.plans.retain(|_, item| item.expires > now);
        self.drafts.retain(|_, item| item.expires > now);
        self.recovery.retain(|_, item| item.expires > now);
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

/// Structure evidence captured after dispatch or during recovery.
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
    /// Whether the unknown operation was reviewed and released.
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

/// Evidence requiring explicit human review before freeing a durable barrier.
pub struct Recovery {
    /// Short-lived token that binds the current observations.
    pub token: Uuid,
    /// Unsettled operation.
    pub operation: Operation,
    /// Real database structure observations, in reference order.
    pub evidence: Vec<Evidence>,
}

/// Independent GUI plan engine. Existing MCP authorization and ledger are separate.
#[derive(Clone)]
pub struct Engine {
    pending: Arc<Mutex<Pending>>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    persistent: Option<(ProfileStore, Journal)>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            pending: Arc::new(Mutex::new(Pending::default())),
            reads: Arc::new(Semaphore::new(4)),
            writes: Arc::new(Semaphore::new(2)),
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
        match tokio::time::timeout(APPLY_WAIT, &mut worker).await {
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
            // Readback is observational. The engine acknowledgment is authoritative
            // even if an external writer changed the structure again before readback.
            let check = if operation.state == OperationState::Succeeded {
                readback_check
            } else {
                ReadbackCheck::Current
            };
            operation.readback = bounded(readback(&lease, &operation.affected, check))
                .await
                .unwrap_or_default();
            self.invalidate(&operation)?;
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

    /// Recheck the stopped worker and return database evidence for explicit review.
    pub async fn inspect_recovery(&self, handle: &SessionHandle, id: Uuid) -> Result<Recovery> {
        let _permit = self.reads.try_acquire().map_err(|_| limit())?;
        let (_ownership, _lease, operation, evidence, owner) =
            self.check_recovery(handle, id).await?;
        let token = Uuid::new_v4();
        let mut pending = self.pending()?;
        pending.expire();
        pending
            .recovery
            .retain(|_, entry| entry.id != id || entry.owner != owner);
        if pending.recovery.len() >= MAX_PLANS {
            return Err(limit());
        }
        pending.recovery.insert(
            token,
            RecoveryRef {
                id,
                owner,
                expires: Instant::now() + TTL,
                evidence: evidence_digest(&evidence)?,
            },
        );
        Ok(Recovery {
            token,
            operation,
            evidence,
        })
    }

    /// Resolve a reviewed barrier with no retry and no assertion about the original DDL.
    pub async fn resolve(
        &self,
        handle: &SessionHandle,
        id: Uuid,
        token: Uuid,
        confirmed: bool,
    ) -> Result<Operation> {
        let _permit = self.reads.try_acquire().map_err(|_| limit())?;
        if !confirmed {
            return Err(blocked("Explicit recovery confirmation is required"));
        }
        let (_ownership, _lease, operation, evidence, owner) =
            self.check_recovery(handle, id).await?;
        let verified = {
            let mut pending = self.pending()?;
            pending.expire();
            pending
                .recovery
                .remove(&token)
                .filter(|entry| entry.id == id && entry.owner == owner)
        }
        .ok_or_else(schema::stale)?;
        let digest = evidence_digest(&evidence)?;
        if digest != verified.evidence {
            return Err(schema::stale());
        }
        self.record_recovery(handle, operation, evidence, digest, false)
            .await
    }

    /// On an explicit new Save, finish observation of older work without executing DDL.
    pub async fn prepare_save(&self, handle: &SessionHandle) -> Result<Option<Operation>> {
        let _permit = self.reads.try_acquire().map_err(|_| limit())?;
        let profile = handle.schema_binding().ok_or_else(missing)?.profile();
        let (profiles, journal) = self.persistence()?;
        verify_profile(profiles, profile).await?;
        let records = journal
            .pending(handle.summary().driver_id.as_str().to_owned())
            .await?;
        let item = match records.as_slice() {
            [] => return Ok(None),
            [item]
                if item.profile == profile.profile_id
                    && item.profile_revision == profile.revision =>
            {
                item
            }
            _ => {
                return Err(Error::failed_precondition(
                    ErrorCode::SCHEMA_UNSETTLED,
                    "A previous structure change could not be verified from this connection",
                ));
            }
        };
        let (_ownership, _lease, operation, evidence, _) =
            self.check_recovery(handle, item.id).await?;
        if evidence.is_empty()
            || operation
                .affected
                .iter()
                .zip(&evidence)
                .any(|(target, proof)| target != &proof.target)
        {
            return Err(blocked(
                "Complete native structure could not be verified for recovery",
            ));
        }
        let digest = evidence_digest(&evidence)?;
        self.record_recovery(handle, operation, evidence, digest, true)
            .await
            .map(Some)
    }

    async fn record_recovery(
        &self,
        handle: &SessionHandle,
        mut operation: Operation,
        evidence: Vec<Evidence>,
        digest: String,
        automatic: bool,
    ) -> Result<Operation> {
        let profile = handle.schema_binding().ok_or_else(missing)?.profile();
        let (profiles, _) = self.persistence()?;
        let _profile = lock_profile(profiles, profile).await?;
        operation.readback = evidence;
        operation.resolved = Some(Resolved {
            evidence_digest: digest,
            automatic,
            confirmed_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        });
        self.invalidate(&operation)?;
        self.persistence()?.1.store(operation.clone()).await?;
        Ok(operation)
    }

    fn invalidate(&self, operation: &Operation) -> Result<()> {
        let mut pending = self.pending()?;
        pending.snapshots.retain(|_, reference| {
            reference.profile != Some(operation.profile)
                || !operation.affected.contains(&reference.target)
        });
        pending.plans.retain(|_, plan| {
            (plan.profile != operation.profile && plan.marker.scope != operation.marker.scope)
                || !plan
                    .steps
                    .iter()
                    .any(|step| operation.affected.contains(&step.target))
        });
        Ok(())
    }

    async fn check_recovery<'a>(
        &self,
        handle: &'a SessionHandle,
        id: Uuid,
    ) -> Result<(
        std::fs::File,
        SchemaLease<'a>,
        Operation,
        Vec<Evidence>,
        Owner,
    )> {
        let (profiles, journal) = self.persistence()?;
        let binding = handle.schema_binding().ok_or_else(missing)?;
        let profile = binding.profile();
        let driver = handle.summary().driver_id.as_str().to_owned();
        let ownership = journal.ownership(driver.clone()).await?;
        let mut operation = journal
            .get(id)
            .await?
            .filter(|item| {
                item.driver == driver && item.profile == profile.profile_id && item.unsettled()
            })
            .ok_or_else(missing)?;
        let owner = Owner::new(handle, binding.epoch());
        if operation.session == owner.session {
            return Err(blocked(
                "Use a new validated session to verify the original worker has stopped",
            ));
        }
        verify_profile(profiles, profile).await?;
        let lease = bounded(handle.schema_lease(Some(owner.epoch))).await?;
        if bounded(lease.recovery_marker()).await?.scope != operation.marker.scope {
            return Err(missing());
        }
        if !bounded(lease.recovery_stopped(operation.marker.clone())).await? {
            return Err(blocked(
                "The original database worker could still be running",
            ));
        }
        let evidence = bounded(readback(
            &lease,
            &operation.affected,
            ReadbackCheck::Recovery,
        ))
        .await?;
        operation.state = OperationState::Unknown;
        Ok((ownership, lease, operation, evidence, owner))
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
    let syntax = lease.syntax()?;
    let marker = lease.recovery_marker().await?;
    let atomicity = atomicity(&syntax);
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
        if !seen.insert((
            base.target.catalog.to_ascii_lowercase(),
            base.target.schema.clone(),
            base.target.name.to_ascii_lowercase(),
        )) {
            return Err(blocked(
                "This stage accepts independent targets in multi-step plans",
            ));
        }
        validation::action(&draft.action)?;
        let live = lease.snapshot(base.target.clone()).await?;
        if live.target != base.target || live.guard()? != base.guard {
            return Err(schema::stale());
        }
        check_action(&live, &draft.action)?;
        let change = Change {
            database: live.target.catalog.clone(),
            table: live.target.name.clone(),
            action: draft.action,
        };
        let inspection = lease.inspect(change.clone()).await?;
        if compiler::check_inspection(&change, &inspection, &syntax).map_err(plan_error)?
            != compiler::Effect::Apply
        {
            return Err(schema::stale());
        }
        let sql = compiler::compile(&change, &syntax).map_err(plan_error)?.sql;
        sql_bytes += sql.len();
        if sql_bytes > MAX_PLAN_BYTES {
            return Err(limit());
        }
        let step = Step {
            target: live.target,
            guard: base.guard,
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
    Ok((marker, atomicity, steps))
}

fn check_action(snapshot: &Snapshot, action: &Action) -> Result<()> {
    if snapshot.target.kind != SchemaKind::Table {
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
    if steps
        .iter()
        .any(|step| matches!(step.step.change.action, Action::RenameTable { .. }))
    {
        return Err(blocked("A table rename requires its own plan"));
    }
    let is_drop = |step: &PreviewStep| matches!(step.step.change.action, Action::DropTable { .. });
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

fn atomicity(syntax: &sqarvo_driver_api::ddl::Syntax) -> Atomicity {
    if syntax.transactional {
        Atomicity::Transactional
    } else {
        Atomicity::ImplicitCommit
    }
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
    if let Action::RenameTable { new_table } = &step.change.action {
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
    // A confirmed intermediate implicit-commit step may not remove the barrier.
    let mut persisted = operation.clone();
    if operation.state == OperationState::Succeeded && end < operation.steps.len() {
        persisted.state = OperationState::Running;
    }
    journal.store(persisted).await
}

enum ReadbackCheck {
    Current,
    Recovery,
    Created {
        sequence: Option<u32>,
        fields: Vec<(String, bool)>,
        primary_key: Vec<String>,
    },
    Rename(SnapshotGuard),
}

impl ReadbackCheck {
    fn for_plan(steps: &[Step]) -> Self {
        let [step] = steps else { return Self::Current };
        match &step.change.action {
            Action::RenameTable { .. } => Self::Rename(step.guard.clone()),
            Action::CreateTable {
                columns,
                primary_key,
                ..
            } => Self::Created {
                sequence: step
                    .guard
                    .catalog_sequence
                    .map(|sequence| sequence.wrapping_add(1)),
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
    targets: &[SchemaTarget],
    check: ReadbackCheck,
) -> Result<Vec<Evidence>> {
    let mut evidence = Vec::with_capacity(targets.len());
    for (index, target) in targets.iter().enumerate() {
        let snapshot = lease.snapshot(target.clone()).await?;
        if matches!(
            check,
            ReadbackCheck::Recovery | ReadbackCheck::Created { .. }
        ) && snapshot.exists
            && (snapshot.native_definition.is_none()
                || snapshot.coverage.get("native_definition") != Some(&Availability::Available)
                || snapshot.columns.is_empty())
        {
            return Err(blocked(
                "Complete native structure could not be verified for recovery",
            ));
        }
        if let ReadbackCheck::Rename(source) = &check {
            let matches = if index == 0 {
                !snapshot.exists
            } else {
                index == 1
                    && snapshot.exists
                    && snapshot.object_identity.is_some()
                    && snapshot.object_identity == source.object_identity
                    && snapshot.catalog_sequence
                        == source
                            .catalog_sequence
                            .map(|sequence| sequence.wrapping_add(1))
            };
            if !matches {
                return Err(schema::stale());
            }
        }
        if let ReadbackCheck::Created {
            sequence,
            fields,
            primary_key,
        } = &check
            && (!snapshot.exists
                || sequence.is_some_and(|sequence| {
                    snapshot.object_identity.is_none()
                        || snapshot.catalog_sequence != Some(sequence)
                })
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
        evidence.push(Evidence {
            fingerprint: snapshot.guard()?.fingerprint,
            target: snapshot.target,
            exists: snapshot.exists,
            identity_evidence,
        });
    }
    Ok(evidence)
}

fn evidence_digest(evidence: &[Evidence]) -> Result<String> {
    let encoded =
        serde_json::to_vec(evidence).map_err(|_| blocked("Could not encode recovery evidence"))?;
    Ok(schema::hash(&encoded))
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

    #[test]
    fn expired_plan_and_recovery_evidence_are_removed_together() {
        let mut pending = Pending::default();
        let plan = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let snapshot = Uuid::new_v4();
        let recovery = Uuid::new_v4();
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
        pending.recovery.insert(
            recovery,
            RecoveryRef {
                id: operation,
                owner: owner.clone(),
                expires,
                evidence: "fixture".to_owned(),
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
        assert_eq!(pending.recovery.len(), 0);
        assert_eq!(pending.drafts.len(), 1);
    }
}
