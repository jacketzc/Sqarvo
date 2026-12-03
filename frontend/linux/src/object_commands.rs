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
use crate::proto::services::v1::{ObjectKind, ObjectRef};
use crate::tabs::TabSet;
use crate::tree::{KindGroup, TreePanel};
use crate::workspace_context::object_scope;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Open,
    NewTable,
    DesignTable,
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
        let revision = registry.saved(&profile)?.revision;
        Some(Owner { profile, revision })
    }

    fn design_supported(&self, scope: &ObjectRef, kinds: &[ObjectKind]) -> bool {
        kinds.contains(&ObjectKind::Table)
            && self
                .registry
                .upgrade()
                .and_then(|registry| registry.capabilities_for_session(&scope.session_id))
                .is_some_and(|names| names.iter().any(|name| name == "schema_table_design"))
    }

    pub(crate) fn can_create_draft(&self, scope: &ObjectRef, kinds: &[ObjectKind]) -> bool {
        self.design_supported(scope, kinds)
    }

    fn supported(&self, command: Command, target: &Target) -> bool {
        match command {
            Command::Open => target.single_kind().is_some_and(is_browsable),
            Command::NewTable => self.design_supported(&target.scope, &target.kinds),
            Command::DesignTable => {
                target.single_kind() == Some(ObjectKind::Table)
                    && self.design_supported(&target.scope, &target.kinds)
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
            Command::ViewDdl,
            Command::CopyName,
            Command::CopyQualifiedName,
            Command::CopyDdl,
            Command::Refresh,
            Command::NewTable,
        ]
        .into_iter()
        .filter(|&command| self.supported(command, &target))
        .map(|command| {
            let enabled =
                owner.is_some() && (command != Command::CopyDdl || !self.ddl_copy_pending.get());
            let commands = Rc::downgrade(self);
            let (target, guard, owner) = (Rc::clone(&target), Rc::clone(&guard), owner.clone());
            Entry::action(
                command.label(),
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
            Command::NewTable | Command::DesignTable => {
                let (Some(owner), Some(tabs)) = (owner, self.tabs.upgrade()) else {
                    return;
                };
                let existing = command == Command::DesignTable;
                let reference = if existing {
                    &target.objects[0]
                } else {
                    &target.scope
                };
                if let Err(message) =
                    tabs.open_design(&owner.profile, owner.revision, reference, existing)
                {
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
        }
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

fn qualified_name(object: &ObjectRef, profile: sqarvo_sql_analysis::Profile) -> String {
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
