//! Additional PostgreSQL browse sessions owned by a saved profile's discovery session.

use super::*;
use crate::backend::database_scope::{self, DRIVER_ID, database, params_for_database};
use crate::backend::metadata::MetadataError;
use crate::backend::worker::Companion;
use crate::proto::services::v1::{ObjectKind, ObjectRef};

// The normal browsing session and existing tab limits remain independent. Closing
// sessions still count until their release is confirmed, including Connect timeouts.
const MAX_DATABASE_ROUTES: usize = 8;
const MAX_ROUTE_WAITERS: usize = 8;

pub(super) type OpenReply = oneshot::Sender<Result<BrowseSession, OpenFailure>>;

pub(super) struct OpenFailure {
    pub(super) failure: ConnectionFailure,
    pub(super) release: Option<ReleaseTarget>,
}

impl From<ConnectionFailure> for OpenFailure {
    fn from(failure: ConnectionFailure) -> Self {
        Self {
            failure,
            release: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct ReleaseTarget {
    pub(super) connection_id: String,
    pub(super) session_id: String,
}

impl ReleaseTarget {
    pub(super) fn from_session(session: &BrowseSession) -> Self {
        Self {
            connection_id: session.connection_id.clone(),
            session_id: session.session_id.clone(),
        }
    }
}
type RouteResult = Result<String, MetadataError>;
type RouteSink = Box<dyn FnOnce(RouteResult)>;

pub(super) struct BrowseBackend {
    companion: Companion,
    exit_watch: RefCell<Option<gtk::glib::JoinHandle<()>>>,
    exited: Cell<bool>,
}

impl BrowseBackend {
    pub(super) fn client(&self) -> BackendClient {
        self.companion.client.clone()
    }

    pub(super) fn exited(&self) -> bool {
        self.exited.get()
    }
}

impl Drop for BrowseBackend {
    fn drop(&mut self) {
        if let Some(watch) = self.exit_watch.take() {
            watch.abort();
        }
    }
}

pub(super) fn browse_label(display_name: &str) -> &str {
    display_name
        .rsplit_once(" [browse:")
        .filter(|(_, suffix)| {
            suffix
                .strip_suffix(']')
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        })
        .map_or(display_name, |(label, _)| label)
}

pub(super) struct Route {
    backend: Rc<BrowseBackend>,
    request_name: String,
    profile: String,
    root_session: String,
    database: String,
    profile_params: ConnectionParams,
    retiring_session: RefCell<Option<String>>,
    opening_timed_out: Cell<bool>,
    state: RefCell<RouteState>,
}

enum RouteState {
    Opening(Vec<RouteSink>),
    Ready {
        session: Box<BrowseSession>,
        hub: Rc<MetadataHub>,
    },
    Closing,
    Unconfirmed(Option<ReleaseTarget>),
    Closed,
}

fn unavailable() -> MetadataError {
    MetadataError::SessionLost {
        message: l10n::t("object_tree.target_unavailable").to_owned(),
    }
}

fn release_unconfirmed() -> MetadataError {
    MetadataError::Other {
        code: "postgresql.browse_release_unconfirmed".to_owned(),
        message: l10n::t("object_tree.disconnect_timeout").to_owned(),
    }
}

fn at_limit() -> MetadataError {
    MetadataError::Other {
        code: "postgresql.browse_session_limit".to_owned(),
        message: l10n::t("object_tree.database_session_limit").to_owned(),
    }
}

impl ConnectionRegistry {
    pub(super) fn start_metadata_hub(
        self: &Rc<Self>,
        session: &str,
        client: Option<BackendClient>,
        driver_id: &str,
    ) -> Option<Rc<MetadataHub>> {
        let (hub, events) = MetadataHub::spawn_using(
            self.endpoint_path.clone(),
            session.to_owned(),
            client,
            sqarvo_sql_analysis::Profile::from_driver(Some(driver_id)),
        )
        .ok()?;
        let pump = Rc::downgrade(&hub);
        let registry = Rc::downgrade(self);
        let session = session.to_owned();
        gtk::glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(pump) = pump.upgrade() else { break };
                let lost = event.session_lost();
                pump.dispatch(event);
                if lost
                    && let Some(registry) = registry.upgrade()
                    && registry
                        .key_for_session(&session)
                        .is_some_and(|profile| registry.is_postgresql(&profile))
                {
                    registry
                        .retire_snapshot_session(&session, l10n::t("object_tree.fail_no_session"));
                }
            }
        });
        Some(hub)
    }

    pub(crate) fn is_postgresql(&self, profile: &str) -> bool {
        self.entries
            .borrow()
            .iter()
            .any(|entry| entry.key == profile && entry.saved.driver == DRIVER_ID)
    }

    pub(crate) fn has_database_schema(&self, profile: &str) -> bool {
        self.entries.borrow().iter().any(|entry| {
            entry.key == profile && database_scope::has_database_schema(&entry.saved.driver)
        })
    }

    /// Reuse the verified saved profile revision, changing only PostgreSQL's physical Database.
    pub(crate) fn profile_database_params(
        &self,
        profile: &str,
        revision: u64,
        catalog: &str,
    ) -> Option<ConnectionParams> {
        let saved = self.saved(profile)?;
        if saved.revision != revision || (saved.driver == DRIVER_ID && catalog.is_empty()) {
            return None;
        }
        Some(params_for_database(saved.params(), Some(catalog)))
    }

    pub(super) fn current_database_backend(&self) -> Option<Rc<BrowseBackend>> {
        self.database_backend
            .borrow()
            .as_ref()
            .filter(|backend| !backend.exited.get())
            .cloned()
    }

    fn route_current(&self, route: &Route) -> bool {
        !self.closing_database_routes.get()
            && !route.backend.exited.get()
            && self
                .database_backend
                .borrow()
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(active, &route.backend))
            && self.session_for_key(&route.profile).as_deref() == Some(&route.root_session)
            && self.params_for_key(&route.profile).as_ref() == Some(&route.profile_params)
    }

    pub(crate) fn set_database_backend(self: &Rc<Self>, companion: Companion) {
        if self
            .database_backend
            .borrow()
            .as_ref()
            .is_some_and(|backend| {
                backend.companion.pid == companion.pid
                    && backend.companion.client.same_instance(&companion.client)
            })
        {
            return;
        }
        let backend = Rc::new(BrowseBackend {
            companion,
            exit_watch: RefCell::new(None),
            exited: Cell::new(false),
        });
        if let Some(process) = backend.companion.process.clone() {
            let registry = Rc::downgrade(self);
            let backend_ref = Rc::downgrade(&backend);
            let (exited, receive) = oneshot::channel();
            self.worker
                .send(SessionCommand::WatchDatabaseBackend { process, exited });
            let watch = gtk::glib::spawn_future_local(async move {
                if receive.await.is_ok()
                    && let Some(backend) = backend_ref.upgrade()
                {
                    backend.exit_watch.take();
                    backend.exited.set(true);
                    if let Some(registry) = registry.upgrade() {
                        registry.release_exited_database_routes(&backend);
                    }
                }
            });
            backend.exit_watch.replace(Some(watch));
        }
        if self.database_backend.replace(Some(backend)).is_some() {
            self.reset_sessions(l10n::t("object_tree.fail_no_session"));
        }
    }

    pub(crate) fn on_backend_sessions_released(&self, pid: u32) {
        let entries = self.entries.borrow();
        let routes = self.database_routes.borrow();
        let active = self.database_backend.borrow();
        let owners: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry.root_owner.as_ref())
            .chain(routes.iter().map(|route| &route.backend))
            .chain(active.iter())
            .filter(|owner| owner.companion.pid == pid && !owner.exited.replace(true))
            .cloned()
            .collect();
        drop((entries, routes, active));
        for owner in owners {
            if let Some(watch) = owner.exit_watch.take() {
                watch.abort();
            }
            self.release_exited_database_routes(&owner);
        }
    }

    fn release_exited_database_routes(&self, backend: &Rc<BrowseBackend>) {
        let mut released_root = false;
        for entry in self.entries.borrow_mut().iter_mut() {
            if entry
                .root_owner
                .as_ref()
                .is_some_and(|owner| Rc::ptr_eq(owner, backend))
            {
                if let Some(request) = entry.root_request {
                    self.pending.borrow_mut().remove(&request);
                    if let Some(receipt) = self.disconnect_receipts.borrow_mut().remove(&request) {
                        let _ = receipt.send(true);
                    }
                }
                entry.clear_root(l10n::t("object_tree.fail_no_session"));
                released_root = true;
            }
        }
        self.discard_released_profiles();
        let mut waiters = Vec::new();
        let mut released = 0;
        self.database_routes.borrow_mut().retain(|route| {
            if !Rc::ptr_eq(&route.backend, backend) {
                return true;
            }
            match route.state.replace(RouteState::Closed) {
                RouteState::Opening(opening) => {
                    waiters.extend(opening);
                    released += 1;
                }
                RouteState::Closed => (),
                _ => released += 1,
            }
            false
        });
        for sink in waiters {
            sink(Err(unavailable()));
        }
        if released > 0 {
            eprintln!("[browse] PostgreSQL 伴生进程退出，释放 {released} 个浏览会话额度");
        }
        if released_root || released > 0 {
            self.notify();
        }
    }

    pub(crate) fn database_session_is_retiring(&self, session: &str) -> bool {
        self.database_routes
            .borrow()
            .iter()
            .any(|route| route.retiring_session.borrow().as_deref() == Some(session))
    }

    /// Give additional browsing sessions a bounded opportunity to release
    /// before the window tears down the backend, including late Connect replies.
    pub(crate) async fn close_databases_for_shutdown(&self) {
        self.closing_database_routes.set(true);
        self.close_obsolete_database_routes();
        let started = Instant::now();
        while self.database_routes.borrow().iter().any(|route| {
            matches!(
                *route.state.borrow(),
                RouteState::Opening(_) | RouteState::Closing
            )
        }) {
            if started.elapsed() >= DISCONNECT_TIMEOUT {
                eprintln!("[browse] 退出时 PostgreSQL 浏览会话释放未确认");
                break;
            }
            gtk::glib::timeout_future(std::time::Duration::from_millis(50)).await;
        }
    }

    fn with_live_route<T>(
        &self,
        session_id: &str,
        read: impl Fn(&Route, &BrowseSession, &Rc<MetadataHub>) -> T,
    ) -> Option<T> {
        self.database_routes.borrow().iter().find_map(|route| {
            if let RouteState::Ready { session, hub, .. } = &*route.state.borrow()
                && session.session_id == session_id
                && self.route_current(route)
            {
                return Some(read(route, session, hub));
            }
            None
        })
    }

    pub(super) fn database_route_owner(&self, session: &str) -> Option<String> {
        self.with_live_route(session, |route, _, _| route.profile.clone())
    }

    pub(super) fn database_route_hub(&self, session: &str) -> Option<Rc<MetadataHub>> {
        self.with_live_route(session, |_, _, hub| Rc::clone(hub))
    }

    pub(super) fn database_route_capabilities(&self, session: &str) -> Option<Vec<String>> {
        self.with_live_route(session, |_, session, _| session.capabilities.clone())
    }

    pub(crate) fn browse_session_for_object(
        &self,
        profile: &str,
        object: &ObjectRef,
    ) -> Option<String> {
        self.browse_session_for_database(
            profile,
            if self.is_postgresql(profile) {
                Some(database(object)?)
            } else {
                None
            },
        )
    }

    pub(crate) fn browse_session_for_database(
        &self,
        profile: &str,
        database: Option<&str>,
    ) -> Option<String> {
        if !self.is_postgresql(profile) {
            return self.session_for_key(profile);
        }
        let database = database?;
        let root_session = self.session_for_key(profile)?;
        let primary_matches = self.entries.borrow().iter().any(|entry| {
            entry.key == profile
                && entry.database.as_ref().is_some_and(|(actual, params)| {
                    actual == database && params.as_ref() == &entry.saved.params()
                })
        });
        if primary_matches {
            return Some(root_session);
        }
        self.database_routes.borrow().iter().find_map(|route| {
            if route.profile == profile
                && route.database == database
                && self.route_current(route)
                && let RouteState::Ready { session, .. } = &*route.state.borrow()
            {
                return Some(session.session_id.clone());
            }
            None
        })
    }

    /// Catalog discovery rows belong to the root session. All other PostgreSQL
    /// references must come from the live browsing session of their own Database.
    pub(crate) fn tree_reference_is_current(&self, profile: &str, object: &ObjectRef) -> bool {
        if !self.is_postgresql(profile) || object.kind != ObjectKind::Catalog as i32 {
            return self.owns_browse_object(profile, object);
        }
        !object.name.is_empty()
            && object.schema.is_empty()
            && database(object) == Some(object.name.as_str())
            && self.entries.borrow().iter().any(|entry| {
                entry.key == profile
                    && entry.state.is_connected()
                    && entry.session_id == object.session_id
                    && entry
                        .database
                        .as_ref()
                        .is_some_and(|(_, verified)| verified.as_ref() == &entry.saved.params())
            })
    }

    pub(crate) fn owns_browse_object(&self, profile: &str, object: &ObjectRef) -> bool {
        if self.has_database_schema(profile) {
            let valid = match ObjectKind::try_from(object.kind) {
                Ok(ObjectKind::Catalog) => {
                    !object.name.is_empty()
                        && object.schema.is_empty()
                        && database(object) == Some(object.name.as_str())
                }
                Ok(ObjectKind::Schema) => database_scope::schema_node(object),
                Ok(ObjectKind::Unspecified) | Err(_) => false,
                Ok(_) => {
                    !object.schema.is_empty()
                        && !object.catalog.is_empty()
                        && !object.name.is_empty()
                }
            };
            if !valid {
                return false;
            }
        }
        self.browse_session_for_object(profile, object).as_deref() == Some(&object.session_id)
    }

    pub(crate) fn open_browse_database(
        self: &Rc<Self>,
        profile: &str,
        discovered: &ObjectRef,
        sink: RouteSink,
    ) {
        if self.closing_database_routes.get()
            || discovered.kind != ObjectKind::Catalog as i32
            || !self.is_postgresql(profile)
            || !self.tree_reference_is_current(profile, discovered)
        {
            sink(Err(unavailable()));
            return;
        }
        let Some(backend) = self
            .database_backend
            .borrow()
            .clone()
            .filter(|backend| !backend.exited.get())
        else {
            sink(Err(unavailable()));
            return;
        };
        let Some(saved) = self.saved(profile) else {
            sink(Err(unavailable()));
            return;
        };
        let params = saved.params();
        let database = discovered.name.clone();
        if let Some(session) = self.browse_session_for_database(profile, Some(&database)) {
            sink(Ok(session));
            return;
        }
        let mut routes = self.database_routes.borrow_mut();
        routes.retain(|route| !matches!(*route.state.borrow(), RouteState::Closed));
        if let Some(route) = routes
            .iter()
            .find(|route| {
                route.profile == profile
                    && route.database == database
                    && self.route_current(route)
                    && matches!(*route.state.borrow(), RouteState::Opening(_))
            })
            .cloned()
        {
            drop(routes);
            let mut state = route.state.borrow_mut();
            if let RouteState::Opening(waiters) = &mut *state
                && !route.opening_timed_out.get()
                && waiters.len() < MAX_ROUTE_WAITERS
            {
                waiters.push(sink);
                return;
            }
            drop(state);
            sink(Err(if route.opening_timed_out.get() {
                release_unconfirmed()
            } else {
                at_limit()
            }));
            return;
        }
        let full = routes.len() >= MAX_DATABASE_ROUTES;
        let retry = routes.iter().find_map(|route| {
            let same_database = route.profile == profile && route.database == database;
            if (same_database || full)
                && let RouteState::Unconfirmed(target) = &*route.state.borrow()
            {
                return Some((Rc::clone(route), target.clone()));
            }
            None
        });
        let same_database_pending = routes.iter().any(|route| {
            route.profile == profile
                && route.database == database
                && matches!(
                    *route.state.borrow(),
                    RouteState::Opening(_) | RouteState::Closing | RouteState::Unconfirmed(_)
                )
        });
        if let Some((route, target)) = retry {
            drop(routes);
            let registry = Rc::downgrade(self);
            let profile = profile.to_owned();
            let discovered = discovered.clone();
            self.release_database_route(
                &route,
                target,
                Some(Box::new(move |confirmed| {
                    if confirmed && let Some(registry) = registry.upgrade() {
                        registry.open_browse_database(&profile, &discovered, sink);
                    } else {
                        sink(Err(release_unconfirmed()));
                    }
                })),
            );
            return;
        }
        if same_database_pending || full {
            drop(routes);
            sink(Err(if same_database_pending {
                release_unconfirmed()
            } else {
                at_limit()
            }));
            return;
        }
        let route = Rc::new(Route {
            backend,
            request_name: format!("{} [browse:{}]", saved.name, uuid::Uuid::new_v4()),
            profile: profile.to_owned(),
            root_session: discovered.session_id.clone(),
            database: database.clone(),
            profile_params: params.clone(),
            retiring_session: RefCell::new(None),
            opening_timed_out: Cell::new(false),
            state: RefCell::new(RouteState::Opening(vec![sink])),
        });
        routes.push(Rc::clone(&route));
        drop(routes);
        let (reply, receive) = oneshot::channel();
        self.worker.send(SessionCommand::OpenDatabase {
            client: route.backend.companion.client.clone(),
            display_name: route.request_name.clone(),
            params: params_for_database(params, Some(&database)),
            reply,
        });
        let opening = Rc::downgrade(&route);
        gtk::glib::spawn_future_local(async move {
            gtk::glib::timeout_future(CONNECT_TIMEOUT).await;
            let Some(route) = opening.upgrade() else {
                return;
            };
            let waiters = {
                let mut state = route.state.borrow_mut();
                let RouteState::Opening(waiters) = &mut *state else {
                    return;
                };
                route.opening_timed_out.set(true);
                std::mem::take(waiters)
            };
            // Complete the UI wait promptly. The owning worker still awaits its
            // original native outcome so a late Connect cannot leak a session.
            for sink in waiters {
                sink(Err(release_unconfirmed()));
            }
        });
        let registry = Rc::downgrade(self);
        let worker = self.worker.commands.clone();
        gtk::glib::spawn_future_local(async move {
            let opened = receive.await;
            let Some(registry) = registry.upgrade() else {
                let target = match opened {
                    Ok(Ok(session)) => Some(ReleaseTarget::from_session(&session)),
                    Ok(Err(OpenFailure { failure, release }))
                        if failure.code() == "transport.unconfirmed" =>
                    {
                        release
                    }
                    _ => return,
                };
                let (reply, _) = oneshot::channel();
                let _ = worker.send(SessionCommand::CloseDatabase {
                    client: route.backend.companion.client.clone(),
                    display_name: route.request_name.clone(),
                    target,
                    reply,
                });
                return;
            };
            let RouteState::Opening(waiters) = route.state.replace(RouteState::Closed) else {
                return;
            };
            let result = match opened {
                Ok(Ok(session)) => {
                    let id = session.session_id.clone();
                    if registry.route_current(&route)
                        && let Some(hub) = registry.start_metadata_hub(
                            &id,
                            Some(route.backend.companion.client.clone()),
                            &session.driver_id,
                        )
                    {
                        route.state.replace(RouteState::Ready {
                            session: Box::new(session),
                            hub,
                        });
                        Ok(id)
                    } else {
                        registry.release_database_route(
                            &route,
                            Some(ReleaseTarget::from_session(&session)),
                            None,
                        );
                        Err(unavailable())
                    }
                }
                Ok(Err(OpenFailure { failure, release })) => {
                    if failure.code() == "transport.unconfirmed" {
                        route.state.replace(RouteState::Unconfirmed(release));
                    }
                    Err(MetadataError::Other {
                        code: failure.code().to_owned(),
                        message: failure.detail().to_owned(),
                    })
                }
                Err(_) => Err(unavailable()),
            };
            for sink in waiters {
                sink(result.clone());
            }
        });
    }

    fn release_database_route(
        &self,
        route: &Rc<Route>,
        target: Option<ReleaseTarget>,
        settled: Option<Box<dyn FnOnce(bool)>>,
    ) {
        if let Some(target) = &target {
            route
                .retiring_session
                .replace(Some(target.session_id.clone()));
        }
        route.state.replace(RouteState::Closing);
        let (reply, result) = oneshot::channel();
        self.worker.send(SessionCommand::CloseDatabase {
            client: route.backend.companion.client.clone(),
            display_name: route.request_name.clone(),
            target: target.clone(),
            reply,
        });
        let route = Rc::clone(route);
        gtk::glib::spawn_future_local(async move {
            let result = result.await.unwrap_or(Err(target));
            let confirmed = route.backend.exited.get() || result.is_ok();
            route.state.replace(if confirmed {
                RouteState::Closed
            } else {
                let target = result.err().flatten();
                if let Some(target) = &target {
                    route
                        .retiring_session
                        .replace(Some(target.session_id.clone()));
                }
                eprintln!("[browse] PostgreSQL 数据库浏览会话释放未确认");
                RouteState::Unconfirmed(target)
            });
            if let Some(settled) = settled {
                settled(confirmed);
            }
        });
    }

    pub(super) fn close_obsolete_database_routes(&self) {
        for route in self.database_routes.borrow().iter() {
            if !self.route_current(route) {
                self.close_known_route(route);
            }
        }
    }

    fn close_known_route(&self, route: &Rc<Route>) {
        let target = match &*route.state.borrow() {
            RouteState::Ready { session, .. } => Some(ReleaseTarget::from_session(session)),
            RouteState::Unconfirmed(target) => target.clone(),
            _ => return,
        };
        self.release_database_route(route, target, None);
    }

    pub(super) fn retire_database_route(&self, session_id: &str) -> bool {
        let route = self
            .database_routes
            .borrow()
            .iter()
            .find(|route| {
                matches!(&*route.state.borrow(), RouteState::Ready { session, .. }
                if session.session_id == session_id)
            })
            .cloned();
        if let Some(route) = route {
            self.close_known_route(&route);
            self.notify();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgresql_discovery_and_schema_references_have_distinct_session_rules() {
        let (registry, _events) = ConnectionRegistry::load(PathBuf::from("/unused.sock")).unwrap();
        let profile = registry.upsert_profile(SavedConnection {
            profile_id: "fixture".into(),
            driver: DRIVER_ID.into(),
            database: "Primary".into(),
            revision: 7,
            ..Default::default()
        });
        let saved = registry.params_for_key(&profile).unwrap();
        assert_eq!(
            registry.profile_database_params(&profile, 7, "peer"),
            Some(ConnectionParams {
                database: "peer".into(),
                ..saved
            })
        );
        assert!(
            registry
                .profile_database_params(&profile, 6, "peer")
                .is_none()
        );
        assert!(registry.profile_database_params(&profile, 7, "").is_none());
        {
            let mut entries = registry.entries.borrow_mut();
            let entry = &mut entries[0];
            entry.state = ConnectionState::Connected;
            entry.session_id = "discovery".into();
            entry.database = Some(("Primary".into(), Box::new(entry.saved.params())));
        }

        let schema = ObjectRef {
            kind: ObjectKind::Schema as i32,
            name: "public".into(),
            catalog: "Primary".into(),
            session_id: "discovery".into(),
            ..Default::default()
        };
        assert!(registry.tree_reference_is_current(&profile, &schema));
        assert!(!registry.owns_browse_object(
            &profile,
            &ObjectRef {
                kind: ObjectKind::Table as i32,
                ..schema.clone()
            }
        ));
        assert!(!registry.tree_reference_is_current(
            &profile,
            &ObjectRef {
                catalog: "primary".into(),
                ..schema.clone()
            }
        ));
        assert!(!registry.tree_reference_is_current(
            &profile,
            &ObjectRef {
                session_id: "stale".into(),
                ..schema.clone()
            }
        ));
        let peer = ObjectRef {
            kind: ObjectKind::Catalog as i32,
            name: "peer".into(),
            catalog: "peer".into(),
            schema: String::new(),
            session_id: "discovery".into(),
        };
        assert!(registry.tree_reference_is_current(&profile, &peer));
        assert!(!registry.owns_browse_object(&profile, &peer));
        assert!(!registry.owns_browse_object(
            &profile,
            &ObjectRef {
                catalog: "peer".into(),
                ..schema.clone()
            }
        ));

        let mut edited = registry.saved(&profile).unwrap();
        edited.host = "different.example".into();
        registry.upsert_profile(edited);
        assert!(!registry.tree_reference_is_current(&profile, &peer));
        assert!(!registry.owns_browse_object(&profile, &schema));
    }
}
