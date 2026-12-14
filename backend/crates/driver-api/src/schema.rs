//! Database-native structure and guarded DDL for registered sessions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};

use crate::ddl::Change;

/// Maximum encoded structure size returned by a driver.
pub const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;
/// Maximum records in one structure group.
pub const MAX_GROUP_ITEMS: usize = 512;

/// A leaf object in its native namespace.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SchemaTarget {
    /// Database catalog.
    pub catalog: String,
    /// Schema if the driver distinguishes it from the catalog.
    pub schema: Option<String>,
    /// Resolved object kind.
    pub kind: SchemaKind,
    /// Unquoted native name.
    pub name: String,
}

/// Object kinds addressable in a structure snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SchemaKind {
    /// Base table, possibly with driver-specific options.
    Table,
    /// View.
    View,
}

/// Coverage of an individual feature or the operation itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    /// The driver has sufficient evidence for this feature.
    Available,
    /// The engine has no corresponding concept or action.
    Unsupported,
    /// The driver has no implementation at this stage.
    NotImplemented,
    /// Database privileges restrict the feature.
    PermissionDenied,
    /// Required evidence could not be established.
    Unknown,
}

/// One declared column default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultValue {
    /// Default information is unavailable.
    Unknown,
    /// The declaration has no default.
    Absent,
    /// SQL NULL.
    Null,
    /// Database-native constant text, with quoting as reported.
    Constant(String),
    /// Database-native expression.
    Expression(String),
    /// Exact text is available without a reliable constant/expression classification.
    Native(String),
}

/// A driver-approved type for local field drafts.
pub struct FieldType {
    /// Prototype passed through the normal dialect renderer to choose its base name.
    pub kind: crate::ddl::ColumnType,
    /// Canonical display name.
    pub name: &'static str,
    /// Native spellings with equivalent field parameters.
    pub aliases: &'static [&'static str],
    /// Editable type-dependent properties.
    pub properties: &'static [&'static str],
}

/// Driver semantics available in the local table designer, independent of DDL eligibility.
pub struct FieldCapabilities {
    /// Available types and type-specific properties.
    pub types: Vec<FieldType>,
    /// Properties shared by all fields, plus declared type-dependent properties.
    pub properties: &'static [&'static str],
    /// Supported local index, constraint and table option controls and limits.
    pub structure: &'static [&'static str],
    /// The physical driver version supports the dedicated view preview path.
    pub view_preview: bool,
    /// A dispatched preview can be interrupted without another connection.
    pub view_preview_cancel: bool,
    /// The session is known to be read-only.
    pub read_only: bool,
}

/// One ordered column with native attributes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaColumn {
    /// Unquoted native name.
    pub name: String,
    /// Exact type as reported by the engine.
    pub declared_type: String,
    /// Nullability when established.
    pub nullable: Option<bool>,
    /// Default state.
    pub default: DefaultValue,
    /// Other native attributes. Coverage describes omitted properties.
    pub properties: BTreeMap<String, String>,
}

/// One part of an ordered index key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPart {
    /// Named column, if applicable and known.
    pub column: Option<String>,
    /// Native information such as ordering, collation, prefix length or expression.
    pub properties: BTreeMap<String, String>,
}

/// An index and its ordered components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaIndex {
    /// Native index name.
    pub name: String,
    /// Uniqueness when established.
    pub unique: Option<bool>,
    /// Native index origin and options.
    pub properties: BTreeMap<String, String>,
    /// Ordered key components.
    pub parts: Vec<IndexPart>,
    /// Database-native definition when separately available.
    pub native_definition: Option<String>,
}

/// One constraint with optional declarative details.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaConstraint {
    /// Native constraint kind.
    pub kind: String,
    /// Name when reported.
    pub name: Option<String>,
    /// Referencing columns in declaration order.
    pub columns: Vec<String>,
    /// Referenced columns in declaration order, with implicit columns unset.
    pub referenced_columns: Vec<Option<String>>,
    /// Native expression, actions, and referenced object fields when reported.
    pub properties: BTreeMap<String, String>,
}

/// A related native object or an opaque native definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// Native kind.
    pub kind: String,
    /// Unquoted related object name.
    pub name: String,
    /// Native definition, when safely available.
    pub native_definition: Option<String>,
}

/// Structure assembled from one consistent physical session observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Driver-verified identity.
    pub target: SchemaTarget,
    /// True when the target exists.
    pub exists: bool,
    /// Columns in declaration order.
    pub columns: Vec<SchemaColumn>,
    /// Primary key column names in key order.
    pub primary_key: Vec<String>,
    /// Indexes in deterministic order.
    pub indexes: Vec<SchemaIndex>,
    /// Constraints in deterministic order.
    pub constraints: Vec<SchemaConstraint>,
    /// Dependencies in deterministic order.
    pub dependencies: Vec<Dependency>,
    /// Native table or view options.
    pub options: BTreeMap<String, String>,
    /// Raw definition; may include dynamic engine properties.
    pub native_definition: Option<String>,
    /// SELECT body extracted from a verified native view definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_query: Option<String>,
    /// Engine-normalized definition excluding dynamic statistics.
    pub stable_definition: Option<String>,
    /// Extra native revision or object-identity evidence, separate from the fingerprint.
    pub concurrency: Option<String>,
    /// An opaque physical-table identity that survives a native rename.
    #[serde(default)]
    pub object_identity: Option<String>,
    /// Opaque evidence for a logical object at one native revision, without rename continuity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_identity: Option<String>,
    /// Evidence of a strict creation observed continuously on this native session.
    #[serde(skip)]
    pub creation_evidence: Option<String>,
    /// Native catalog sequence advanced once by a supported rename, if available.
    #[serde(default)]
    pub catalog_sequence: Option<u32>,
    /// Coverage by property group.
    pub coverage: BTreeMap<String, Availability>,
    /// Per-operation write capability in this session.
    pub actions: BTreeMap<String, Availability>,
}

/// Supported change names for capability reporting.
pub const ACTIONS: [&str; 8] = [
    "create_table",
    "add_column",
    "drop_column",
    "rename_column",
    "rename_table",
    "drop_table",
    "create_index",
    "drop_index",
];

/// View write capabilities, scoped independently of table capabilities.
pub const VIEW_ACTIONS: [&str; 3] = ["create_view", "alter_view", "drop_view"];

impl Snapshot {
    /// Start with empty fields and unverified coverage for a resolved identity.
    pub fn new(target: SchemaTarget, exists: bool) -> Self {
        Self {
            target,
            exists,
            columns: Vec::new(),
            primary_key: Vec::new(),
            indexes: Vec::new(),
            constraints: Vec::new(),
            dependencies: Vec::new(),
            options: BTreeMap::new(),
            native_definition: None,
            view_query: None,
            stable_definition: None,
            concurrency: None,
            object_identity: None,
            revision_identity: None,
            creation_evidence: None,
            catalog_sequence: None,
            coverage: BTreeMap::new(),
            actions: BTreeMap::new(),
        }
    }

    /// Validate per-group and total bounds before using a snapshot.
    pub fn check_budget(&self) -> Result<()> {
        let lengths = [
            self.columns.len(),
            self.primary_key.len(),
            self.indexes.len(),
            self.constraints.len(),
            self.dependencies.len(),
            self.options.len(),
            self.coverage.len(),
            self.actions.len(),
        ];
        if lengths.into_iter().any(|len| len > MAX_GROUP_ITEMS)
            || self
                .indexes
                .iter()
                .any(|index| index.parts.len() > MAX_GROUP_ITEMS)
            || self.constraints.iter().any(|constraint| {
                constraint.columns.len() > MAX_GROUP_ITEMS
                    || constraint.referenced_columns.len() > MAX_GROUP_ITEMS
            })
            || serde_json::to_vec(self)
                .map_err(|_| Error::internal("Invalid structure encoding"))?
                .len()
                > MAX_SNAPSHOT_BYTES
        {
            return Err(Error::resource_exhausted(
                ErrorCode::SCHEMA_LIMIT,
                "The structure snapshot exceeds its budget",
            ));
        }
        Ok(())
    }

    /// Produce opaque identity evidence for a caller retaining this observation.
    pub fn identity_evidence(&self) -> Option<String> {
        if let Some(identity) = &self.revision_identity {
            return Some(identity.clone());
        }
        let identity = self.object_identity.as_deref()?;
        let sequence = self
            .catalog_sequence
            .map(|sequence| sequence.to_string())
            .unwrap_or_default();
        Some(hash(
            format!("schema-object-evidence-v1:{identity}:{sequence}").as_bytes(),
        ))
    }

    /// Compute the structural digest and independent concurrency evidence.
    pub fn guard(&self) -> Result<SnapshotGuard> {
        self.check_budget()?;
        let bytes = serde_json::to_vec(&(
            "C1",
            &self.target,
            self.exists,
            &self.columns,
            &self.primary_key,
            &self.indexes,
            &self.constraints,
            &self.dependencies,
            &self.options,
            self.stable_definition
                .as_ref()
                .or(self.native_definition.as_ref()),
            &self.coverage,
        ))
        .map_err(|_| Error::internal("Invalid structure encoding"))?;
        Ok(SnapshotGuard {
            fingerprint: hash(&bytes),
            concurrency: self
                .revision_identity
                .clone()
                .or_else(|| self.concurrency.clone()),
            object_identity: self.object_identity.clone(),
            catalog_sequence: self.catalog_sequence,
        })
    }
}

/// Digest for deterministic structure and opaque local identities.
pub fn hash(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 15)]));
    }
    encoded
}

/// Evidence bound to the plan and rechecked under its driver's concurrency policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotGuard {
    /// Stable structure digest.
    pub fingerprint: String,
    /// Additional native revision evidence.
    pub concurrency: Option<String>,
    /// Driver-derived physical-table identity when available.
    #[serde(default)]
    pub object_identity: Option<String>,
    /// Native catalog sequence when the driver can verify it.
    #[serde(default)]
    pub catalog_sequence: Option<u32>,
}

/// One server-compiled step. SQL and action are never accepted from a raw SQL RPC.
#[derive(Clone, Debug)]
pub struct Step {
    /// Target matched against the original snapshot.
    pub target: SchemaTarget,
    /// Original structure and identity evidence.
    pub guard: SnapshotGuard,
    /// Execution guarantees declared for this change and bound at confirmation.
    pub policy: ExecutionPolicy,
    /// Validated typed change.
    pub change: Change,
    /// Exact driver-dialect statement.
    pub sql: String,
}

/// Engine transaction boundary for a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Atomicity {
    /// One native transaction and commit for the whole plan.
    Transactional,
    /// Each step reaches its own implicit commit boundary.
    ImplicitCommit,
}

/// How the driver protects a change against concurrent database operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcurrencyProtection {
    /// Recheck and dispatch while holding the native write transaction.
    Transaction,
    /// Recheck and dispatch under a native lock that covers the target change.
    NativeLock,
    /// Recheck immediately before dispatch. External changes can still race with dispatch.
    Optimistic,
    /// Use the database's strict operation to decide conflicts at execution.
    NativeConflict,
    /// The driver cannot establish a supported protection strategy.
    Unsupported,
}

/// Independent transaction and concurrency guarantees for one typed step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionPolicy {
    /// Engine settlement boundary.
    pub atomicity: Atomicity,
    /// Scope and timing of concurrency checks.
    pub protection: ConcurrencyProtection,
}

/// Evidence and guarantees observed for this operation on the current session.
pub struct ChangeInspection {
    /// Verified eligibility and dependency information used by the dialect compiler.
    pub metadata: crate::ddl::Inspection,
    /// Guarantees the driver can honor for this typed operation.
    pub policy: ExecutionPolicy,
}

/// Settlement independent of request transport success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// All statements and the required commit were acknowledged.
    Succeeded,
    /// Database confirmed no effects.
    Failed,
    /// Some steps were confirmed before a definite failure.
    Partial,
    /// A statement or commit was dispatched without a reliable response.
    Unknown,
}

/// A statement's effect from a driver response.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepState {
    /// No command for this step entered the database.
    NotRun,
    /// Effect acknowledged by the database.
    Confirmed,
    /// Command received an explicit database rejection.
    Rejected,
    /// Rollback of this effect was acknowledged.
    RolledBack,
    /// Outcome unavailable after dispatch.
    Unconfirmed,
}

/// Receipt for one statement.
#[derive(Clone, Debug)]
pub struct StepResult {
    /// Statement effect.
    pub state: StepState,
    /// Stable sanitized diagnostic code, including warnings on confirmed steps.
    pub error: Option<String>,
}

/// Actual execution receipt.
#[derive(Clone, Debug)]
pub struct Execution {
    /// Overall settlement.
    pub outcome: Outcome,
    /// Ordered receipts, including statements skipped after failure.
    pub steps: Vec<StepResult>,
}

/// Await a typed structure operation after it has entered the driver queue.
pub type Dispatch =
    std::pin::Pin<Box<dyn std::future::Future<Output = sqarvo_common::Result<Execution>> + Send>>;

/// Persistable evidence of the original worker and its database scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryMarker {
    /// Driver-derived digest of the real database identity and visibility domain.
    pub scope: String,
    /// Driver opaque physical worker identity, excluding credentials and paths.
    pub worker: String,
}

/// An unsupported or unproven structure feature.
pub fn unsupported() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver cannot safely perform this schema operation",
    )
}

/// The database no longer matches the original verified structure.
pub fn stale() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_STALE,
        "The database structure or session has changed",
    )
}

/// A native namespace observation or engine reply confirms an occupied name.
pub fn name_conflict() -> Error {
    Error::new(
        ErrorCode::SCHEMA_NAME_CONFLICT,
        ErrorCategory::AlreadyExists,
        "An object already uses this name in the database",
    )
}
