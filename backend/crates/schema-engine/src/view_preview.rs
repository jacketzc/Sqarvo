//! Run ownership for bounded view previews without creating query cursors.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sqarvo_common::{Error, ErrorCode, Result, SessionId};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::view_preview::{Output, Request};
use uuid::Uuid;

use super::{Engine, blocked, limit, validation, verify_profile};

const EARLY_CANCEL_TTL: Duration = Duration::from_secs(10);
const MAX_EARLY_CANCELS: usize = 64;
type Key = (SessionId, Uuid);

#[derive(Default)]
struct Pending {
    active: HashMap<Key, Arc<AtomicBool>>,
    early_cancel: HashMap<Key, Instant>,
}

#[derive(Clone, Default)]
pub(super) struct Registry(Arc<Mutex<Pending>>);

impl Registry {
    fn reserve(&self, key: Key) -> Result<Run> {
        let mut pending = self
            .0
            .lock()
            .map_err(|_| blocked("View preview state unavailable"))?;
        if pending.active.keys().any(|(session, _)| *session == key.0) {
            return Err(blocked("A view preview is already active on this session"));
        }
        pending
            .early_cancel
            .retain(|_, expires| *expires > Instant::now());
        let stopped = Arc::new(AtomicBool::new(pending.early_cancel.remove(&key).is_some()));
        pending.active.insert(key, stopped.clone());
        Ok(Run {
            registry: self.clone(),
            key,
            stopped,
        })
    }

    fn cancel(&self, key: Key) -> Result<()> {
        let mut pending = self
            .0
            .lock()
            .map_err(|_| blocked("View preview state unavailable"))?;
        if let Some(stopped) = pending.active.get(&key) {
            stopped.store(true, Ordering::Release);
            return Ok(());
        }
        pending
            .early_cancel
            .retain(|_, expires| *expires > Instant::now());
        if !pending.early_cancel.contains_key(&key)
            && pending.early_cancel.len() >= MAX_EARLY_CANCELS
        {
            return Err(limit());
        }
        pending
            .early_cancel
            .insert(key, Instant::now() + EARLY_CANCEL_TTL);
        Ok(())
    }
}

struct Run {
    registry: Registry,
    key: Key,
    stopped: Arc<AtomicBool>,
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.registry.0.lock() {
            pending.active.remove(&self.key);
        }
    }
}

struct Waiter(Arc<AtomicBool>);

impl Drop for Waiter {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn structure_session(handle: &SessionHandle) -> Result<&sqarvo_connection::SchemaBinding> {
    handle
        .schema_binding()
        .ok_or_else(|| blocked("A validated structure session is required"))
}

fn validate_id(request_id: Uuid) -> Result<()> {
    if request_id.is_nil() {
        return Err(Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Invalid view preview request identifier",
        ));
    }
    Ok(())
}

impl Engine {
    /// Execute one bounded view preview within the normal structure-session budget.
    ///
    /// The worker owns the session lock until native cleanup settles even when
    /// the caller drops the RPC.
    pub async fn preview_view_data(
        &self,
        handle: SessionHandle,
        request_id: Uuid,
        catalog: String,
        sql: String,
    ) -> Result<Output> {
        validate_id(request_id)?;
        validation::identifier(&catalog)?;
        if sql.len() > sqarvo_driver_api::view_preview::MAX_SQL_BYTES {
            return Err(limit());
        }
        let binding = structure_session(&handle)?;
        let profile = binding.profile().clone();
        let epoch = binding.epoch();
        let profiles = self.persistence()?.0.clone();
        let permit = self
            .reads
            .clone()
            .try_acquire_owned()
            .map_err(|_| limit())?;
        let run = self
            .view_previews
            .reserve((handle.summary().session_id, request_id))?;
        let _waiter = Waiter(run.stopped.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let run = run;
            verify_profile(&profiles, &profile).await?;
            let lease =
                tokio::time::timeout(Duration::from_secs(5), handle.schema_lease(Some(epoch)))
                    .await
                    .map_err(|_| blocked("The structure session is busy"))??;
            let result = lease
                .preview_view_data(Request {
                    catalog,
                    sql,
                    cancelled: run.stopped.clone(),
                })
                .await;
            drop(lease);
            verify_profile(&profiles, &profile).await?;
            result
        })
        .await
        .map_err(|_| blocked("View preview worker did not report its terminal state"))?
    }

    /// Signal only the addressed structure session and preview request.
    pub fn cancel_view_preview(&self, handle: &SessionHandle, request_id: Uuid) -> Result<()> {
        validate_id(request_id)?;
        structure_session(handle)?;
        self.view_previews
            .cancel((handle.summary().session_id, request_id))
    }
}
