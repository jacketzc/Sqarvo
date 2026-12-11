//! Whole-table mutations and their driver capability names.

/// A native whole-table mutation, separate from row edits and structure plans.
#[derive(Clone, Copy)]
pub enum TableAction {
    /// Delete all rows using the database's DELETE semantics.
    Empty,
    /// Invoke native TRUNCATE. Drivers without it must reject this action.
    Truncate,
}

impl TableAction {
    /// Capability name exposed by a driver descriptor.
    #[must_use]
    pub const fn capability(self) -> &'static str {
        match self {
            Self::Empty => "table_empty",
            Self::Truncate => "table_truncate",
        }
    }
}

/// An original editor target in the action's verified physical domain.
#[derive(Clone)]
pub struct ProtectedEditor {
    /// Exact qualified name from the original read.
    pub name: crate::QualifiedName,
    /// Driver-private generation from an editable query, when available.
    pub query_identity: Option<u64>,
}

/// The driver rejected the impact check before dispatching any mutation.
pub const ACTION_IMPACT_CHANGED: sqarvo_common::ErrorCode =
    sqarvo_common::ErrorCode::from_static("table_data.action_impact_changed");

/// A previewed independence claim failed validation before dispatch.
#[must_use]
pub fn impact_changed() -> sqarvo_common::Error {
    sqarvo_common::Error::failed_precondition(
        ACTION_IMPACT_CHANGED,
        "The table action could affect a disconnected editor. No table action was dispatched",
    )
}
