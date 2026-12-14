//! Object commands shared by the navigation tree and the fixed Objects page.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::{Rc, Weak};

use adw::prelude::*;

use crate::backend::metadata::{NodeView, ddl_supported_for, is_browsable};
use crate::backend::table::TableEntry;
use crate::browse::ConnectionRegistry;
use crate::context_menu::Entry;
use crate::data_page::clipboard::tsv::{MAX_BYTES, MAX_FIELD, MAX_ROWS};
use crate::ddl::{DdlPanel, LoadEpoch};
use crate::inspector::Inspector;
use crate::l10n;
use crate::proto::services::v1::{
    ObjectKind, ObjectRef, SchemaDropTable, SchemaDropView, schema_draft_step::Action,
};
use crate::tabs::TabSet;
use crate::tree::{KindGroup, TreePanel};
use crate::workspace_context::{mysql_managed_catalog, object_scope};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Open,
    NewTable,
    DesignTable,
    NewView,
    DesignView,
    DropViews,
    RenameTable,
    DropTables,
    TableAction(crate::tabs::table_actions::Action),
    ViewDdl,
    CopyName,
    CopyQualifiedName,
    CopyDdl,
    Refresh,
}

impl Command {
    pub(crate) fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Open => "object_tree.ctx_menu_open",
            Self::NewTable => "table_design.new_table",
            Self::DesignTable => "table_design.design_table",
            Self::NewView => "object_tree.schema_new_view",
            Self::DesignView => "object_tree.schema_design_view",
            Self::DropViews => "object_tree.schema_drop_views",
            Self::RenameTable => "object_tree.schema_rename_table",
            Self::DropTables => "object_tree.schema_drop_tables",
            Self::TableAction(action) => action.label_key(),
            Self::ViewDdl => "object_tree.ctx_menu_view_ddl",
            Self::CopyName => "object_tree.ctx_menu_copy_name",
            Self::CopyQualifiedName => "object_tree.ctx_menu_copy_qualified_name",
            Self::CopyDdl => "object_tree.ctx_menu_copy_ddl",
            Self::Refresh => "object_tree.ctx_menu_refresh_objects",
        })
    }

    fn id(self) -> &'static str {
        match self {
            Self::Open => "open-object",
            Self::NewTable => "new-table",
            Self::DesignTable => "design-table",
            Self::NewView => "new-view",
            Self::DesignView => "design-view",
            Self::DropViews => "drop-views",
            Self::RenameTable => "rename-table",
            Self::DropTables => "drop-tables",
            Self::TableAction(action) => action.id(),
            Self::ViewDdl => "view-object-ddl",
            Self::CopyName => "copy-object-name",
            Self::CopyQualifiedName => "copy-object-qualified-name",
            Self::CopyDdl => "copy-object-ddl",
            Self::Refresh => "refresh-objects",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub scope: ObjectRef,
    pub kinds: Vec<ObjectKind>,
    /// Exact currently visible selection, in display order.
    pub objects: Vec<ObjectRef>,
}

impl Target {
    pub(crate) fn one(reference: ObjectRef) -> Option<Self> {
        let kind = ObjectKind::try_from(reference.kind).ok()?;
        let scope = object_scope(&reference)?;
        let kinds = KindGroup::for_object_kind(kind)
            .and_then(KindGroup::kinds)
            .unwrap_or_default();
        Some(Self {
            scope,
            kinds,
            objects: vec![reference],
        })
    }

    fn complete(&self) -> bool {
        !self.scope.session_id.is_empty()
            && scope_key(&self.scope).is_some()
            && self.objects.iter().all(|object| {
                !object.name.is_empty()
                    && object_scope(object).is_some_and(|scope| same_scope(&scope, &self.scope))
                    && (self.kinds.is_empty()
                        || self.kinds.iter().any(|k| *k as i32 == object.kind))
            })
    }

    fn single_kind(&self) -> Option<ObjectKind> {
        let [object] = self.objects.as_slice() else {
            return None;
        };
        ObjectKind::try_from(object.kind).ok()
    }
}

fn scope_key(scope: &ObjectRef) -> Option<(&str, &str)> {
    let (name, catalog, schema) = (&scope.name, &scope.catalog, &scope.schema);
    match ObjectKind::try_from(scope.kind).ok()? {
        ObjectKind::Catalog
            if !name.is_empty() && schema.is_empty() && (catalog.is_empty() || name == catalog) =>
        {
            Some((name, ""))
        }
        ObjectKind::Schema if !name.is_empty() && (schema.is_empty() || name == schema) => {
            Some((catalog, name))
        }
        _ => None,
    }
}

pub(crate) fn same_scope(left: &ObjectRef, right: &ObjectRef) -> bool {
    left.session_id == right.session_id
        && left.kind == right.kind
        && scope_key(left).is_some_and(|key| Some(key) == scope_key(right))
}

/// Catalog-wide structure changes invalidate the Schemas on that exact browse session.
pub(crate) fn scope_covers(changed: &ObjectRef, listed: &ObjectRef) -> bool {
    same_scope(changed, listed)
        || (changed.session_id == listed.session_id
            && changed.kind == ObjectKind::Catalog as i32
            && listed.kind == ObjectKind::Schema as i32
            && scope_key(changed)
                .zip(scope_key(listed))
                .is_some_and(|((catalog, _), (listed_catalog, _))| catalog == listed_catalog))
}

pub(crate) type Guard = Rc<dyn Fn() -> bool>;

/// A menu retains its captured profile revision and session until activation or response.
#[derive(Clone, PartialEq, Eq)]
struct Owner {
    profile: String,
    revision: u64,
}

pub(crate) struct Commands {
    registry: Weak<ConnectionRegistry>,
    tree: Weak<TreePanel>,
    tabs: Weak<TabSet>,
    inspector: Weak<Inspector>,
    window: gtk::glib::WeakRef<gtk::Widget>,
    clipboard_revision: Cell<u64>,
    ddl_copy_pending: Rc<Cell<bool>>,
}

/// The metadata hub can retire its callbacks when a browsing session ends.
struct CopyRequest(Rc<Cell<bool>>);

impl Drop for CopyRequest {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl Commands {
    pub(crate) fn new(
        registry: &Rc<ConnectionRegistry>,
        tree: &Rc<TreePanel>,
        tabs: &Rc<TabSet>,
        inspector: &Rc<Inspector>,
        window: &impl IsA<gtk::Widget>,
    ) -> Rc<Self> {
        Rc::new(Self {
            registry: Rc::downgrade(registry),
            tree: Rc::downgrade(tree),
            tabs: Rc::downgrade(tabs),
            inspector: Rc::downgrade(inspector),
            window: window.upcast_ref::<gtk::Widget>().downgrade(),
            clipboard_revision: Cell::new(0),
            ddl_copy_pending: Rc::new(Cell::new(false)),
        })
    }

    fn owner(&self, target: &Target) -> Option<Owner> {
        if !target.complete() {
            return None;
        }
        let registry = self.registry.upgrade()?;
        let profile = registry.key_for_session(&target.scope.session_id)?;
        if !registry.owns_browse_object(&profile, &target.scope)
            || target
                .objects
                .iter()
                .any(|object| !registry.owns_browse_object(&profile, object))
        {
            return None;
        }
        let revision = registry.saved(&profile)?.revision;
        Some(Owner { profile, revision })
    }

    fn structure_supported(&self, scope: &ObjectRef, feature: &str) -> bool {
        self.registry
            .upgrade()
            .and_then(|registry| {
                let profile = registry.key_for_session(&scope.session_id)?;
                let revision = registry.saved(&profile)?.revision;
                registry.profile_database_params(&profile, revision, &scope.catalog)?;
                registry.capabilities_for_session(&scope.session_id)
            })
            .is_some_and(|names| names.iter().any(|name| name == feature))
    }

    fn mysql(&self, scope: &ObjectRef) -> bool {
        self.registry
            .upgrade()
            .and_then(|registry| registry.driver_for_session(&scope.session_id))
            .as_deref()
            == Some("mysql")
    }

    fn writable_profile(&self, target: &Target) -> bool {
        self.owner(target).is_some_and(|owner| {
            self.registry
                .upgrade()
                .and_then(|registry| registry.saved(&owner.profile))
                .is_some_and(|saved| !saved.read_only)
        })
    }

    pub(crate) fn create_command(&self, target: &Target) -> Option<Command> {
        [Command::NewTable, Command::NewView]
            .into_iter()
            .find(|command| self.supported(*command, target))
    }

    fn supported(&self, command: Command, target: &Target) -> bool {
        if self.mysql(&target.scope) {
            match command {
                // MySQL has no verified dependency coverage for these operations.
                Command::RenameTable | Command::DropTables => return false,
                Command::NewTable
                | Command::DesignTable
                | Command::NewView
                | Command::DesignView
                | Command::DropViews
                | Command::TableAction(_)
                    if ObjectKind::try_from(target.scope.kind) != Ok(ObjectKind::Catalog)
                        || !scope_key(&target.scope).is_some_and(|(catalog, schema)| {
                            mysql_managed_catalog(catalog, schema)
                        }) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        match command {
            Command::Open => target.single_kind().is_some_and(is_browsable),
            Command::NewTable => {
                target.kinds.contains(&ObjectKind::Table)
                    && self.structure_supported(&target.scope, "schema_table_design")
            }
            Command::NewView => {
                target.kinds.contains(&ObjectKind::View)
                    && self.structure_supported(&target.scope, "schema_view_design")
                    && self.writable_profile(target)
            }
            Command::DesignView => {
                target.single_kind() == Some(ObjectKind::View)
                    && self.structure_supported(&target.scope, "schema_view_design")
            }
            Command::DropViews => {
                !target.objects.is_empty()
                    && target
                        .objects
                        .iter()
                        .all(|object| object.kind == ObjectKind::View as i32)
                    && self.structure_supported(&target.scope, "schema_view_drop")
                    && self.writable_profile(target)
            }
            Command::DesignTable => {
                target.single_kind() == Some(ObjectKind::Table)
                    && self.structure_supported(&target.scope, "schema_table_design")
            }
            Command::TableAction(action) => {
                target.single_kind() == Some(ObjectKind::Table)
                    && self.structure_supported(&target.scope, action.capability())
            }
            Command::RenameTable | Command::DropTables => {
                !target.objects.is_empty()
                    && (command == Command::DropTables || target.objects.len() == 1)
                    && target
                        .objects
                        .iter()
                        .all(|object| object.kind == ObjectKind::Table as i32)
                    && self.structure_supported(&target.scope, "schema_table_design")
                    && self.writable_profile(target)
            }
            Command::ViewDdl | Command::CopyDdl => target.single_kind().is_some_and(|kind| {
                self.registry
                    .upgrade()
                    .and_then(|r| r.capabilities_for_session(&target.scope.session_id))
                    .is_some_and(|capabilities| ddl_supported_for(kind, &capabilities))
            }),
            Command::CopyName | Command::CopyQualifiedName => !target.objects.is_empty(),
            Command::Refresh => !target.kinds.is_empty(),
        }
    }

    pub(crate) fn entries(self: &Rc<Self>, target: Target, guard: Guard) -> Vec<Entry> {
        let owner = self.owner(&target);
        let target = Rc::new(target);
        [
            Command::Open,
            Command::DesignTable,
            Command::DesignView,
            Command::ViewDdl,
            Command::CopyName,
            Command::CopyQualifiedName,
            Command::CopyDdl,
            Command::RenameTable,
            Command::DropTables,
            Command::TableAction(crate::tabs::table_actions::Action::Empty),
            Command::TableAction(crate::tabs::table_actions::Action::Truncate),
            Command::DropViews,
            Command::Refresh,
            Command::NewTable,
            Command::NewView,
        ]
        .into_iter()
        .filter(|&command| self.supported(command, &target))
        .map(|command| {
            let disabled = match command {
                Command::TableAction(_) if !self.writable_profile(&target) => {
                    Some(l10n::t("object_tree.table_action_read_only"))
                }
                _ => None,
            };
            let enabled = owner.is_some()
                && disabled.is_none()
                && (command != Command::CopyDdl || !self.ddl_copy_pending.get());
            let commands = Rc::downgrade(self);
            let (target, guard, owner) = (Rc::clone(&target), Rc::clone(&guard), owner.clone());
            Entry::action(
                &disabled.map_or_else(
                    || command.label().to_owned(),
                    |reason| format!("{} ({reason})", command.label()),
                ),
                enabled,
                Rc::new(move || {
                    if let Some(commands) = commands.upgrade() {
                        commands.execute(command, &target, &guard, owner.as_ref());
                    }
                }),
            )
            .with_id(command.id())
        })
        .collect()
    }

    pub(crate) fn run(self: &Rc<Self>, command: Command, target: Target, guard: Guard) {
        self.execute(command, &target, &guard, self.owner(&target).as_ref());
    }

    fn valid(&self, target: &Target, guard: &Guard, owner: Option<&Owner>) -> bool {
        owner.is_some() && self.owner(target).as_ref() == owner && guard()
    }

    fn captured_guard(self: &Rc<Self>, target: &Target, guard: &Guard, owner: &Owner) -> Guard {
        let commands = Rc::downgrade(self);
        let (target, guard, owner) = (target.clone(), Rc::clone(guard), owner.clone());
        Rc::new(move || {
            commands
                .upgrade()
                .is_some_and(|commands| commands.valid(&target, &guard, Some(&owner)))
        })
    }

    fn hint(&self, message: &str) {
        if let Some(tree) = self.tree.upgrade() {
            tree.show_hint(message);
        }
    }

    fn execute(
        self: &Rc<Self>,
        command: Command,
        target: &Target,
        guard: &Guard,
        owner: Option<&Owner>,
    ) {
        if !self.valid(target, guard, owner) || !self.supported(command, target) {
            self.hint(l10n::t("object_tree.target_unavailable"));
            return;
        }
        match command {
            Command::TableAction(action) => {
                let (Some(owner), Some(tabs)) = (owner, self.tabs.upgrade()) else {
                    return;
                };
                if !self.writable_profile(target) {
                    self.hint(l10n::t("object_tree.table_action_read_only"));
                    return;
                }
                tabs.confirm_table_action(
                    action,
                    target.objects[0].clone(),
                    owner.profile.clone(),
                    owner.revision,
                    self.captured_guard(target, guard, owner),
                );
            }
            Command::RenameTable | Command::DropTables | Command::DropViews => {
                let Some(owner) = owner else { return };
                self.schema_command(
                    command,
                    target,
                    self.captured_guard(target, guard, owner),
                    owner.clone(),
                );
            }
            Command::NewTable | Command::DesignTable | Command::NewView | Command::DesignView => {
                let (Some(owner), Some(tabs)) = (owner, self.tabs.upgrade()) else {
                    return;
                };
                let existing = matches!(command, Command::DesignTable | Command::DesignView);
                let mut scope = target.scope.clone();
                if !existing && self.mysql(&scope) && scope.catalog.is_empty() {
                    scope.catalog.clone_from(&scope.name);
                }
                let reference = if existing { &target.objects[0] } else { &scope };
                if let Err(message) = tabs.open_design(
                    &owner.profile,
                    owner.revision,
                    reference,
                    existing,
                    command == Command::NewView,
                ) {
                    self.hint(&message);
                }
            }
            Command::Open => {
                let reference = target.objects[0].clone();
                let Some(tabs) = self.tabs.upgrade() else {
                    return;
                };
                if let Err(message) = tabs.open_table(TableEntry {
                    display_name: reference.name.clone(),
                    kind: ObjectKind::try_from(reference.kind).unwrap_or_default(),
                    reference,
                }) {
                    self.hint(&message);
                }
            }
            Command::ViewDdl | Command::CopyDdl => {
                let reference = target.objects[0].clone();
                let weak = Rc::downgrade(self);
                let (target, guard, owner) = (target.clone(), Rc::clone(guard), owner.cloned());
                let still_current: Guard = Rc::new(move || {
                    weak.upgrade().is_some_and(|commands| {
                        commands.valid(&target, &guard, owner.as_ref())
                            && commands.supported(command, &target)
                    })
                });
                if command == Command::ViewDdl {
                    self.view_ddl(reference, still_current);
                } else {
                    self.copy_ddl(reference, still_current);
                }
            }
            Command::CopyName | Command::CopyQualifiedName => {
                self.next_clipboard_revision();
                let driver = self
                    .registry
                    .upgrade()
                    .and_then(|r| r.driver_for_session(&target.scope.session_id));
                let profile = sqarvo_sql_analysis::Profile::from_driver(driver.as_deref());
                if let Some(text) = names_for_clipboard(
                    &target.objects,
                    profile,
                    command == Command::CopyQualifiedName,
                ) {
                    self.copy(&text);
                } else {
                    self.hint(l10n::t("data_page.clipboard_bounds"));
                }
            }
            Command::Refresh => {
                let Some(owner) = owner else { return };
                self.refresh_scope(owner, target);
            }
        }
    }

    fn refresh_scope(&self, owner: &Owner, target: &Target) {
        if let Some(tree) = self.tree.upgrade() {
            tree.refresh_object_scope(&owner.profile, target);
        }
        if let Some(tabs) = self.tabs.upgrade() {
            tabs.refresh_objects_scope(&target.scope, &target.kinds);
        }
        if let Some(inspector) = self.inspector.upgrade() {
            inspector.refresh_object_scope(&target.scope, &target.kinds);
        }
    }

    /// Refresh each affected loaded tree/list group once. The Inspector keeps its
    /// own exact pinned object or column parent, and ignores unrelated changes.
    pub(crate) fn refresh_structure_scopes(
        &self,
        profile: &str,
        revision: u64,
        change: &crate::tabs::structure::Change,
    ) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let owner = Owner {
            profile: profile.to_owned(),
            revision,
        };
        if change.sql_server_hints {
            if registry.saved(profile).is_some_and(|saved| {
                saved.revision == revision
                    && saved.driver == crate::backend::database_scope::SQL_SERVER
            }) && let Some(session) = registry.session_for_key(profile)
            {
                if let Some(tree) = self.tree.upgrade() {
                    tree.refresh_sql_server_structure_scopes(profile, &session, change);
                }
                if let Some(tabs) = self.tabs.upgrade() {
                    tabs.invalidate_sql_server_objects_scope(&session, change);
                }
            }
        } else {
            self.refresh_exact_structure_scopes(&registry, &owner, change);
        }
        if let Some(inspector) = self.inspector.upgrade()
            && let Some(session) = inspector.session_id()
            && registry.key_for_session(&session).as_deref() == Some(profile)
        {
            inspector.refresh_structure_change(&session, change);
        }
    }

    fn refresh_exact_structure_scopes(
        &self,
        registry: &ConnectionRegistry,
        owner: &Owner,
        change: &crate::tabs::structure::Change,
    ) {
        let profile = &owner.profile;
        let mut scopes: Vec<Target> = Vec::new();
        for item in &change.objects {
            let Some(session_id) = registry.browse_session_for_object(profile, item) else {
                continue;
            };
            let reference = ObjectRef {
                session_id,
                ..item.clone()
            };
            let Some(target) = Target::one(reference) else {
                continue;
            };
            if let Some(scope) = scopes.iter_mut().find(|scope| {
                same_scope(&scope.scope, &target.scope) && scope.kinds == target.kinds
            }) {
                scope.objects.extend(target.objects);
            } else {
                scopes.push(target);
            }
        }
        for catalog in &change.catalogs {
            let Some(session_id) = registry.browse_session_for_database(profile, Some(catalog))
            else {
                continue;
            };
            let scope = ObjectRef {
                session_id,
                catalog: catalog.clone(),
                name: catalog.clone(),
                kind: ObjectKind::Catalog as i32,
                ..Default::default()
            };
            let kinds = [
                ObjectKind::Table,
                ObjectKind::View,
                ObjectKind::MaterializedView,
                ObjectKind::Function,
                ObjectKind::Procedure,
                ObjectKind::Trigger,
            ]
            .to_vec();
            scopes.retain(|target| !same_scope(&target.scope, &scope));
            scopes.push(Target {
                scope,
                kinds,
                objects: Vec::new(),
            });
        }
        let tabs = self.tabs.upgrade();
        let tree = self.tree.upgrade();
        for target in scopes {
            if self.owner(&target).as_ref() != Some(owner) {
                continue;
            }
            if let Some(tree) = &tree {
                tree.refresh_structure_scope(profile, &target);
            }
            if let Some(tabs) = &tabs {
                tabs.invalidate_objects_scope(&target.scope, &target.kinds);
            }
        }
    }

    fn schema_command(
        self: &Rc<Self>,
        command: Command,
        target: &Target,
        current: Guard,
        owner: Owner,
    ) {
        let (Some(tabs), Some(window)) = (self.tabs.upgrade(), self.window.upgrade()) else {
            return;
        };
        let target = target.clone();
        let driver = self
            .registry
            .upgrade()
            .and_then(|registry| registry.driver_for_session(&target.scope.session_id));
        gtk::glib::spawn_future_local(async move {
            let action = if command == Command::RenameTable {
                let Some(new_name) =
                    ask_rename(&window, &target.objects[0], driver.as_deref()).await
                else {
                    return;
                };
                Action::RenameTable(new_name)
            } else if command == Command::DropViews {
                Action::DropView(SchemaDropView {})
            } else {
                Action::DropTable(SchemaDropTable {})
            };
            if !current() {
                return;
            }
            tabs.review_object_schema(
                owner.profile,
                owner.revision,
                target.objects,
                action,
                current,
            );
        });
    }

    fn view_ddl(&self, reference: ObjectRef, still_current: Guard) {
        let (Some(window), Some(registry)) = (self.window.upgrade(), self.registry.upgrade())
        else {
            return;
        };
        let epoch = Rc::new(LoadEpoch::default());
        let panel = DdlPanel::new(Rc::clone(&epoch));
        let registry = Rc::downgrade(&registry);
        panel.attach_resolver(Rc::new(move |object| {
            registry.upgrade()?.hub_for_session(&object.session_id)
        }));
        let node = NodeView {
            display_name: reference.name.clone(),
            kind: ObjectKind::try_from(reference.kind).unwrap_or_default(),
            reference,
            has_children: false,
            comment: String::new(),
            list_metadata: None,
        };
        let metrics = crate::layout::metrics();
        let dialog = adw::Dialog::builder()
            .title(Command::ViewDdl.label())
            .content_width(metrics.workspace_target_width)
            .content_height(metrics.workspace_target_height)
            .build();
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new(Command::ViewDdl.label(), &node.path_label());
        header.set_title_widget(Some(&title));
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        content.set_content(Some(panel.widget()));
        dialog.set_child(Some(&content));
        let token = epoch.begin();
        panel.show_guarded(node, token, Some(still_current));
        dialog.connect_closed(move |_| panel.clear());
        dialog.present(Some(&window));
    }

    fn copy_ddl(self: &Rc<Self>, reference: ObjectRef, still_current: Guard) {
        let Some(hub) = self
            .registry
            .upgrade()
            .and_then(|registry| registry.hub_for_session(&reference.session_id))
        else {
            self.hint(l10n::t("object_tree.target_unavailable"));
            return;
        };
        if self.ddl_copy_pending.replace(true) {
            self.hint(l10n::t("object_tree.object_copy_in_progress"));
            return;
        }
        self.hint(l10n::t("object_tree.object_copy_in_progress"));
        let revision = self.next_clipboard_revision();
        let weak = Rc::downgrade(self);
        let request = CopyRequest(Rc::clone(&self.ddl_copy_pending));
        hub.request_ddl(
            reference,
            Rc::new(move |result| {
                let _request = &request;
                let Some(commands) = weak.upgrade() else {
                    return;
                };
                if commands.clipboard_revision.get() != revision {
                    return;
                }
                if !still_current() {
                    commands.hint(l10n::t("object_tree.target_unavailable"));
                    return;
                }
                match result {
                    Ok(ddl) if ddl.ddl.is_empty() => {
                        commands.hint(l10n::t("data_page.ddl_empty_title"));
                    }
                    Ok(ddl) => commands.copy(&ddl.ddl),
                    Err(error) => {
                        commands.hint(&format!("{} ({})", error.headline(), error.code()));
                    }
                }
            }),
        );
    }

    fn next_clipboard_revision(&self) -> u64 {
        let next = self.clipboard_revision.get().wrapping_add(1);
        self.clipboard_revision.set(next);
        next
    }

    fn copy(&self, text: &str) {
        if text.len() > MAX_BYTES {
            self.hint(l10n::t("data_page.clipboard_bounds"));
        } else if let Some(window) = self.window.upgrade() {
            let content = gtk::gdk::ContentProvider::for_value(&text.to_value());
            if window.clipboard().set_content(Some(&content)).is_ok() {
                self.hint(l10n::t("object_tree.object_copied"));
            } else {
                self.hint(l10n::t("data_page.clipboard_write"));
            }
        }
    }
}

async fn ask_rename(
    parent: &gtk::Widget,
    reference: &ObjectRef,
    driver: Option<&str>,
) -> Option<String> {
    use crate::schema_dialog::{SchemaDialog, Size};
    use crate::schema_settlement::{driver_name, label};

    let dialog = SchemaDialog::new(parent, Command::RenameTable.label(), Size::Small)?;
    let object = qualified_name(reference, sqarvo_sql_analysis::Profile::from_driver(driver));
    let context = driver.map_or(object.clone(), |id| {
        format!("{object} · {}", driver_name(id))
    });
    let summary = label(&context);
    summary.add_css_class("schema-dialog-summary");
    dialog.content().append(&summary);
    dialog
        .content()
        .append(&label(l10n::t("object_tree.schema_rename_body")));

    let name = l10n::t("object_tree.schema_new_name");
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_activates_default(false);
    entry.update_property(&[gtk::accessible::Property::Label(name)]);
    let field_name = gtk::Label::new(Some(name));
    field_name.set_xalign(0.0);
    let fields = gtk::Box::new(
        gtk::Orientation::Horizontal,
        crate::layout::metrics().schema_dialog_item_gap,
    );
    fields.append(&field_name);
    fields.append(&entry);
    dialog.content().append(&fields);

    let cancel = SchemaDialog::button(l10n::t("object_tree.schema_cancel"));
    let preview = SchemaDialog::button(l10n::t("object_tree.schema_preview"));
    dialog.end_actions().append(&cancel);
    dialog.end_actions().append(&preview);
    dialog.set_cancel(&cancel);
    preview.set_sensitive(false);
    entry.connect_changed({
        let preview = preview.downgrade();
        let old = reference.name.clone();
        move |entry| {
            if let Some(preview) = preview.upgrade() {
                let text = entry.text();
                preview.set_sensitive(!text.trim().is_empty() && text.as_str() != old);
            }
        }
    });
    dialog
        .choose(&preview)
        .await
        .then(|| entry.text().to_string())
}

fn names_for_clipboard(
    objects: &[ObjectRef],
    profile: sqarvo_sql_analysis::Profile,
    qualified: bool,
) -> Option<String> {
    if objects.len() > MAX_ROWS {
        return None;
    }
    let mut text = String::new();
    for (index, object) in objects.iter().enumerate() {
        if object.name.len() > MAX_FIELD
            || (qualified
                && object.catalog.len() + object.schema.len() + object.name.len() > MAX_FIELD)
        {
            return None;
        }
        let name = if qualified {
            Cow::Owned(qualified_name(object, profile))
        } else {
            Cow::Borrowed(&*object.name)
        };
        let separator = index != 0;
        if name.len() > MAX_FIELD || text.len() + name.len() + usize::from(separator) > MAX_BYTES {
            return None;
        }
        if separator {
            text.push('\n');
        }
        text.push_str(&name);
    }
    Some(text)
}

pub(crate) fn qualified_name(object: &ObjectRef, profile: sqarvo_sql_analysis::Profile) -> String {
    [&object.catalog, &object.schema, &object.name]
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(|part| sqarvo_sql_analysis::identifier_sql(part, profile))
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(session: &str, schema: &str) -> ObjectRef {
        ObjectRef {
            session_id: session.to_owned(),
            catalog: "main".to_owned(),
            schema: schema.to_owned(),
            name: "a.b\"c".to_owned(),
            kind: ObjectKind::Table as i32,
        }
    }

    #[test]
    fn object_command_target_requires_one_current_scope_and_kind() {
        let target = Target::one(table("browse-a", "public")).unwrap();
        assert!(target.complete());
        for object in [table("browse-b", "public"), table("browse-a", "other")] {
            let mixed = Target {
                objects: vec![target.objects[0].clone(), object],
                ..target.clone()
            };
            assert!(!mixed.complete());
        }
        let mut mixed = target.clone();
        mixed.objects[0].kind = ObjectKind::View as i32;
        assert!(!mixed.complete());
        assert!(!Target::one(table("", "public")).unwrap().complete());
    }

    #[test]
    fn qualified_copy_preserves_identifier_boundaries() {
        assert_eq!(
            qualified_name(&table("browse-a", ""), sqarvo_sql_analysis::Profile::SQLite),
            "\"main\".\"a.b\"\"c\""
        );
    }

    #[test]
    fn object_command_copy_rejects_oversized_names_and_selections() {
        let profile = sqarvo_sql_analysis::Profile::SQLite;
        let mut object = table("browse-a", "");
        object.name = "x".repeat(MAX_FIELD);
        assert!(names_for_clipboard(&[object.clone()], profile, false).is_some());
        assert!(names_for_clipboard(&[object.clone()], profile, true).is_none());
        assert!(
            names_for_clipboard(&vec![object; MAX_BYTES / MAX_FIELD + 1], profile, false).is_none()
        );
        let object = table("browse-a", "");
        assert!(names_for_clipboard(&vec![object; MAX_ROWS + 1], profile, false).is_none());
    }
}
