//! Whole-table dispatch and per-database exclusion against guided edits.

use super::{Error, ErrorCode, ObjectRef, QueryId, Result, SessionHandle, SessionManager};
use sqarvo_driver_api::table_action::{
    ACTION_IMPACT_CHANGED, ProtectedEditor, TableAction, impact_changed,
};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::{Arc, PoisonError};
use tokio::sync::RwLock;

pub(super) const UNSETTLED_TABLE_ACTION: u64 = u64::MAX;
const RETAINED_EDITOR_SCOPES: usize = 256;
const TABLE_ACTION_OUTCOME_UNKNOWN: ErrorCode =
    ErrorCode::from_static("table_data.action_outcome_unknown");

pub(super) fn table_action_unsettled() -> Error {
    Error::failed_precondition(
        TABLE_ACTION_OUTCOME_UNKNOWN,
        "A whole-table action could not be verified. Re-open the workspace after checking the database",
    )
}

pub(super) fn table_action_busy() -> Error {
    Error::failed_precondition(
        ErrorCode::from_static("table_data.action_session_busy"),
        "Finish the current session operation before running or refreshing after a whole-table action",
    )
}

#[derive(Default)]
pub(super) struct TableActionDomains {
    epochs: Mutex<HashMap<String, Arc<RwLock<u64>>>>,
    query_scopes: Mutex<VecDeque<RetainedEditor>>,
    browse_scopes: Mutex<VecDeque<RetainedEditor>>,
}

/// Physical identity used only for comparing table-action impact.
#[derive(Clone, PartialEq, Eq)]
pub struct ImpactScope(String);

struct RetainedEditor {
    id: QueryId,
    object: ObjectRef,
    scope: ImpactScope,
    query_identity: Option<u64>,
}

impl TableActionDomains {
    pub(super) fn scope(&self, domain: Option<&str>) -> Result<(Arc<RwLock<u64>>, bool)> {
        let Some(domain) = domain else {
            return Ok((Arc::default(), false));
        };
        let mut domains = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(epoch) = domains.get(domain) {
            return Ok((Arc::clone(epoch), true));
        }
        domains.retain(|_, epoch| {
            Arc::strong_count(epoch) > 1
                || epoch
                    .try_read()
                    .map_or(true, |epoch| *epoch == UNSETTLED_TABLE_ACTION)
        });
        if domains.len() >= 256 {
            return Err(Error::new(
                ErrorCode::from_static("table_data.action_scope_limit"),
                sqarvo_common::ErrorCategory::ResourceExhausted,
                "Too many database identities are active in the workspace",
            ));
        }
        let epoch = Arc::default();
        domains.insert(domain.to_owned(), Arc::clone(&epoch));
        Ok((epoch, true))
    }
}

impl SessionManager {
    /// Look up physical identity and original object evidence issued by this process.
    pub fn retained_editor(
        &self,
        id: &QueryId,
        object: &ObjectRef,
    ) -> Option<(ImpactScope, ProtectedEditor)> {
        [
            &self.table_action_domains.query_scopes,
            &self.table_action_domains.browse_scopes,
        ]
        .into_iter()
        .find_map(|scopes| {
            scopes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|editor| &editor.id == id && &editor.object == object)
                .map(|editor| {
                    (
                        editor.scope.clone(),
                        ProtectedEditor {
                            name: editor.object.qualified_name.clone(),
                            query_identity: editor.query_identity,
                        },
                    )
                })
        })
    }

    /// Include closing sessions until their native cleanup has completed.
    pub async fn editor_session_released(&self, object: &ObjectRef) -> bool {
        !self
            .sessions
            .read()
            .await
            .values()
            .any(|session| session.summary.session_id == object.session_id)
    }
}

impl SessionHandle {
    pub(super) async fn target_action_epoch(
        &self,
        object: &ObjectRef,
    ) -> Result<(Arc<RwLock<u64>>, bool)> {
        match self.session.table_target_domain(object).await? {
            Some(domain) => self.table_action_domains.scope(Some(&domain)),
            None => Ok((Arc::clone(&self.table_action_epoch), false)),
        }
    }

    /// Resolve a physical domain without serializing paths or native IDs.
    pub async fn table_action_impact_scope(
        &self,
        object: &ObjectRef,
    ) -> Result<Option<ImpactScope>> {
        Ok(self
            .session
            .table_target_domain(object)
            .await?
            .map(ImpactScope))
    }

    pub(super) async fn retain_editor_scope(
        &self,
        id: QueryId,
        object: &ObjectRef,
        query_identity: Option<u64>,
        query: bool,
    ) {
        let Ok(Some(scope)) = self.table_action_impact_scope(object).await else {
            return;
        };
        // Keep recent evidence independently of edit authority and session lifetime.
        let history = if query {
            &self.table_action_domains.query_scopes
        } else {
            &self.table_action_domains.browse_scopes
        };
        let mut scopes = history.lock().unwrap_or_else(PoisonError::into_inner);
        if scopes.len() == RETAINED_EDITOR_SCOPES {
            scopes.pop_front();
        }
        scopes.push_back(RetainedEditor {
            id,
            object: object.clone(),
            scope,
            query_identity,
        });
    }

    /// Preview isolation without holding a database lock over the RPC round trip.
    pub async fn table_action_is_independent(
        &self,
        object: ObjectRef,
        action: TableAction,
        editor: ProtectedEditor,
    ) -> Result<bool> {
        let _execution = self.execution.try_lock().map_err(|_| table_action_busy())?;
        if self.transaction().is_some() || self.is_disconnecting() {
            return Ok(false);
        }
        self.table_data_provider()?
            .table_action_is_independent(object, action, editor)
            .await
    }

    /// Run a whole-table mutation with the same execution lock as transactions.
    pub async fn execute_table_action(
        &self,
        object: ObjectRef,
        action: TableAction,
        guarded: Vec<(ImpactScope, ProtectedEditor)>,
    ) -> Result<()> {
        if !self.table_action_scope_known {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "The database identity could not be verified for a whole-table action",
            ));
        }
        let _guard = self.execution.try_lock().map_err(|_| table_action_busy())?;
        let _owner = self
            .query_lifecycle
            .owner
            .try_lock()
            .map_err(|_| table_action_busy())?;
        let (target_epoch, known) = self.target_action_epoch(&object).await?;
        if !known || !Arc::ptr_eq(&target_epoch, &self.table_action_epoch) {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "Whole-table operations require a verified primary database domain",
            ));
        }
        let mut epoch = target_epoch.try_write().map_err(|_| table_action_busy())?;
        if *epoch == UNSETTLED_TABLE_ACTION {
            return Err(table_action_unsettled());
        }
        if self.transaction().is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "Finish the current transaction before running a whole-table action",
            ));
        }
        if self.is_disconnecting() {
            return Err(Error::not_found(
                ErrorCode::SESSION_NOT_FOUND,
                "The session is closing",
            ));
        }
        let mut editors = Vec::with_capacity(guarded.len());
        if !guarded.is_empty() {
            let target = self
                .table_action_impact_scope(&object)
                .await?
                .ok_or_else(impact_changed)?;
            for (scope, editor) in guarded {
                if scope != target {
                    return Err(impact_changed());
                }
                editors.push(editor);
            }
        }
        let provider = self.table_data_provider()?;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            provider.execute_guarded_table_action(object, action, editors),
        )
        .await;
        let result = match result {
            Ok(Err(error)) if error.code() == ACTION_IMPACT_CHANGED => return Err(error),
            other => other,
        };
        // The domain write lock has excluded guided edits throughout dispatch.
        // Invalidate their proofs before releasing it unless dispatch was refused.
        *epoch += 1;
        self.edit_slot().take();
        match result {
            Ok(Err(error)) if error.code() == TABLE_ACTION_OUTCOME_UNKNOWN => {
                *epoch = UNSETTLED_TABLE_ACTION;
                self.query_lifecycle.disconnecting.cancel();
                self.session.retire_table_snapshot();
                Err(error)
            }
            Ok(result) => result,
            Err(_) => {
                *epoch = UNSETTLED_TABLE_ACTION;
                self.query_lifecycle.disconnecting.cancel();
                self.session.retire_table_snapshot();
                Err(Error::new(
                    TABLE_ACTION_OUTCOME_UNKNOWN,
                    sqarvo_common::ErrorCategory::Timeout,
                    "The table action did not settle before its deadline; the session was retired",
                ))
            }
        }
    }
}
