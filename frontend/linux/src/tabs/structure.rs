//! Fan out observed structure changes to the workspaces sharing their profile and scope.
use super::*;
use crate::backend::execution::ExecutionSnapshot;
use crate::proto::services::v1::{
    PreviewPlanResponse, SchemaObjectKind, SchemaOperation, SchemaOperationState, SchemaStepState,
    SchemaTarget,
};
use sqarvo_sql_analysis::{
    Scope,
    structure::{StructureHint, StructureKind},
};

pub(crate) fn reference(target: &SchemaTarget) -> Option<ObjectRef> {
    let kind = match SchemaObjectKind::try_from(target.kind).ok()? {
        SchemaObjectKind::Table => ObjectKind::Table,
        SchemaObjectKind::View => ObjectKind::View,
        SchemaObjectKind::Unspecified => return None,
    };
    Some(ObjectRef {
        catalog: target.catalog.clone(),
        schema: target.schema.clone().unwrap_or_default(),
        name: target.name.clone(),
        kind: kind as i32,
        ..Default::default()
    })
}

#[derive(Default)]
pub(crate) struct Change {
    pub(crate) objects: Vec<ObjectRef>,
    pub(crate) catalogs: Vec<String>,
    pub(crate) views_in_catalogs: Vec<String>,
    deleted: Vec<ObjectRef>,
    rename: Option<(ObjectRef, ObjectRef)>,
    // SQL can resolve differently cased identifiers. Service receipts retain exact names.
    sql_names: bool,
    pub(crate) sql_server_hints: bool,
}

impl Change {
    fn candidate_name(&self, left: &str, right: &str) -> bool {
        left == right
            || (self.sql_names && left.eq_ignore_ascii_case(right))
            || (self.sql_server_hints
                && (!left.is_ascii() || !right.is_ascii())
                && left.to_lowercase() == right.to_lowercase())
    }

    /// Hint matching may retire several case variants. The caller reloads each
    /// stored reference on its own verified session, regardless of collation.
    pub(crate) fn affects_sql_server_scope(&self, scope: &ObjectRef, kinds: &[ObjectKind]) -> bool {
        let Some(database) = crate::backend::database_scope::database(scope) else {
            return false;
        };
        self.catalogs
            .iter()
            .any(|catalog| self.candidate_name(catalog, database))
            || (scope.kind == ObjectKind::Schema as i32
                && self.objects.iter().any(|target| {
                    self.candidate_name(database, &target.catalog)
                        && self.candidate_name(&scope.name, &target.schema)
                        && ObjectKind::try_from(target.kind).is_ok_and(|kind| kinds.contains(&kind))
                }))
    }

    /// An unresolved preview may read any source table in its bound catalog.
    pub(super) fn affects_view_data_preview(
        &self,
        catalog: &str,
        source_tables: Option<&[String]>,
        sqlite: bool,
    ) -> bool {
        let same_catalog = |candidate: &str| {
            self.candidate_name(catalog, candidate)
                || (sqlite && catalog.eq_ignore_ascii_case(candidate))
        };
        self.catalogs
            .iter()
            .any(|candidate| same_catalog(candidate))
            || self.objects.iter().any(|target| {
                same_catalog(&target.catalog)
                    && source_tables.is_none_or(|tables| {
                        target.kind == ObjectKind::Table as i32
                            && tables.iter().any(|source| {
                                source == &target.name
                                    || (sqlite && source.eq_ignore_ascii_case(&target.name))
                            })
                    })
            })
    }

    pub(crate) fn matches(&self, reference: &ObjectRef) -> bool {
        self.catalogs
            .iter()
            .any(|catalog| self.candidate_name(catalog, &reference.catalog))
            || (reference.kind == ObjectKind::View as i32
                && self
                    .views_in_catalogs
                    .iter()
                    .any(|catalog| self.candidate_name(catalog, &reference.catalog)))
            || self.objects.iter().any(|target| {
                target.kind == reference.kind
                    && self.candidate_name(&target.catalog, &reference.catalog)
                    && self.candidate_name(&target.schema, &reference.schema)
                    && self.candidate_name(&target.name, &reference.name)
            })
    }

    pub(crate) fn affects_completion(
        &self,
        catalog: &str,
        lookup: &crate::backend::assist::Lookup,
        resolved: Option<&[ObjectRef]>,
        driver: Option<&str>,
    ) -> bool {
        use crate::backend::database_scope::{SQL_SERVER, has_database_schema};

        let database_has_schemas = driver.is_some_and(has_database_schema);
        let default_schema = (driver == Some(SQL_SERVER)).then_some("dbo");
        let same_name = |candidate: &str, target: &str| self.candidate_name(candidate, target);
        let broad = |candidate: &str| {
            self.catalogs
                .iter()
                .any(|target| same_name(candidate, target))
        };
        let matches_scope = |database: &str, schema: Option<&str>, object: &ObjectRef| {
            same_name(database, &object.catalog)
                && schema.is_none_or(|schema| same_name(schema, &object.schema))
        };
        match &lookup.scope {
            Scope::Local => false,
            Scope::Objects(qualified) => {
                let qualifier = qualified.as_deref();
                let (database, schema) = if database_has_schemas {
                    (catalog, qualifier.or(default_schema))
                } else {
                    (qualifier.unwrap_or(catalog), None)
                };
                broad(database)
                    || self.objects.iter().any(|object| {
                        matches_scope(database, schema, object)
                            && object
                                .name
                                .to_lowercase()
                                .contains(&lookup.stem.to_lowercase())
                    })
            }
            Scope::Fields { relations, .. } => {
                resolved.is_some_and(|objects| objects.iter().any(|object| self.matches(object)))
                    || relations.iter().any(|relation| {
                        let qualifier = relation.catalog.as_deref();
                        let (database, schema) = if database_has_schemas {
                            (catalog, qualifier)
                        } else {
                            (qualifier.unwrap_or(catalog), None)
                        };
                        broad(database)
                            || self.objects.iter().any(|object| {
                                matches_scope(database, schema, object)
                                    && same_name(&object.name, &relation.name)
                            })
                            || (resolved.is_none()
                                && self
                                    .views_in_catalogs
                                    .iter()
                                    .any(|target| same_name(database, target)))
                    })
            }
        }
    }

    fn confirmed_missing(&self, object: &ObjectRef) -> bool {
        let identity = ResourceIdentity::new("", object);
        self.deleted.contains(&identity.object)
    }
}

impl TabHandle {
    pub(super) fn current_data_resource(&self) -> Option<ResourceIdentity> {
        let TabKind::Table { resource, .. } = &self.kind else {
            return None;
        };
        let reference = self.data.as_ref()?.table_reference()?;
        Some(ResourceIdentity::new(&resource.profile_id, &reference))
    }
}

impl TabSet {
    /// A SchemaService receipt carries authoritative exact or conservative scope.
    pub(in crate::tabs) fn dispatch_structure_change(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        owner_tab: Option<&str>,
        operation: &SchemaOperation,
    ) {
        self.dispatch_structure_receipt(profile, revision, owner_tab, operation, None, None);
    }

    pub(super) fn dispatch_structure_receipt(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        owner_tab: Option<&str>,
        operation: &SchemaOperation,
        rename: Option<(&SchemaTarget, &SchemaTarget)>,
        plan: Option<&PreviewPlanResponse>,
    ) {
        if !matches!(
            SchemaOperationState::try_from(operation.state),
            Ok(SchemaOperationState::Succeeded
                | SchemaOperationState::Partial
                | SchemaOperationState::Unknown)
        ) {
            return;
        }
        let targets: Vec<&SchemaTarget> = if let Some(plan) = plan {
            plan.steps
                .iter()
                .zip(&operation.steps)
                .filter(|(_, receipt)| {
                    matches!(
                        SchemaStepState::try_from(receipt.state),
                        Ok(SchemaStepState::Confirmed | SchemaStepState::Unconfirmed)
                    )
                })
                .flat_map(|(step, _)| step.affected_targets.iter())
                .collect()
        } else {
            operation.affected_targets.iter().collect()
        };
        let mut views_in_catalogs: Vec<_> = targets
            .iter()
            .filter(|target| target.kind == SchemaObjectKind::Table as i32)
            .map(|target| target.catalog.clone())
            .collect();
        views_in_catalogs.sort();
        views_in_catalogs.dedup();
        let mut deleted: Vec<_> = operation
            .readback
            .iter()
            .filter(|item| !item.exists)
            .filter_map(|item| reference(item.target.as_ref()?))
            .collect();
        if let Some(plan) = plan {
            deleted.extend(
                plan.steps
                    .iter()
                    .zip(&operation.steps)
                    .filter(|(step, receipt)| {
                        matches!(step.action.as_str(), "drop_table" | "drop_view")
                            && receipt.state == SchemaStepState::Confirmed as i32
                    })
                    .filter_map(|(step, _)| reference(step.target.as_ref()?)),
            );
        }
        let change = Change {
            objects: targets
                .iter()
                .filter_map(|target| reference(target))
                .collect(),
            views_in_catalogs,
            deleted,
            rename: rename.and_then(|(a, b)| Some((reference(a)?, reference(b)?))),
            ..Default::default()
        };
        self.publish_structure_change(profile, revision, owner_tab, &change);
    }

    pub(in crate::tabs) fn dispatch_uncertain_structure(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        owner_tab: Option<&str>,
        plan: &PreviewPlanResponse,
    ) {
        let change = Change {
            objects: plan
                .steps
                .iter()
                .flat_map(|step| &step.affected_targets)
                .filter_map(reference)
                .collect(),
            ..Default::default()
        };
        self.publish_structure_change(profile, revision, owner_tab, &change);
    }

    pub(super) fn dispatch_query_structure(self: &Rc<Self>, run: &ExecutionSnapshot, count: usize) {
        let Some(owner) = run.structure_owner.as_ref() else {
            return;
        };
        let Some(registry) = self.context.registry.as_ref() else {
            return;
        };
        if registry.session_for_key(&owner.profile) != owner.browse_session {
            return;
        }
        let change = query_structure_change(
            &run.driver_id,
            run.actual_catalog.as_deref(),
            &run.structure_hints,
            count,
        );
        self.publish_structure_change(&owner.profile, owner.revision, Some(&run.tab_id), &change);
    }

    fn publish_structure_change(
        self: &Rc<Self>,
        profile: &str,
        revision: u64,
        owner_tab: Option<&str>,
        change: &Change,
    ) {
        if (change.catalogs.is_empty() && change.objects.is_empty())
            || self
                .context
                .registry
                .as_ref()
                .and_then(|registry| registry.saved(profile))
                .is_none_or(|saved| saved.revision != revision)
        {
            return;
        }
        for tab in self.tabs() {
            if tab.bound_connection() != profile {
                continue;
            }
            if let Some(page) = &tab.sql {
                page.invalidate_completion_scope(change);
            }
            self.invalidate_view_data_preview(&tab, change);
            if owner_tab == Some(tab.id.as_str()) {
                continue;
            }
            if let (Some(data), Some(resource)) = (&tab.data, tab.current_data_resource())
                && tab.session().is_some()
                && !data.structure_is_missing()
                && change.matches(&resource.object)
            {
                let renamed = change
                    .rename
                    .as_ref()
                    .filter(|(old, new)| {
                        &resource.object == old
                            && !data.schema_has_pending_edits()
                            && self
                                .find_table_tab(&ResourceIdentity::new(profile, new))
                                .is_none()
                    })
                    .map(|(_, new)| new);
                self.context.worker.invalidate_table(&tab.id);
                data.invalidate_structure(
                    renamed,
                    renamed.is_none() && change.confirmed_missing(&resource.object),
                );
                data.retry_structure();
            }
            if let Some(design) = tab.current_design_resource()
                && change.matches(&design.object)
                && change
                    .rename
                    .as_ref()
                    .is_none_or(|(old, _)| &design.object != old)
            {
                self.invalidate_design_snapshot(&tab, change.confirmed_missing(&design.object));
            }
            if let Some(page) = &tab.sql
                && page
                    .schema_edit_target()
                    .is_some_and(|object| change.matches(&object))
            {
                page.invalidate_result_structure();
            }
        }
        self.refresh_tab_names();
        if let Some(commands) = self
            .objects
            .borrow()
            .as_ref()
            .and_then(|page| page.commands.borrow().clone())
        {
            commands.refresh_structure_scopes(profile, revision, change);
        }
    }
}

fn query_structure_change(
    driver: &str,
    actual_catalog: Option<&str>,
    hints: &[StructureHint],
    count: usize,
) -> Change {
    let postgresql = driver == crate::backend::database_scope::DRIVER_ID;
    // PostgreSQL's analyzer folds unquoted names and preserves quoted case.
    let mut change = Change {
        sql_names: !postgresql,
        sql_server_hints: driver == crate::backend::database_scope::SQL_SERVER,
        ..Default::default()
    };
    let mut add_catalog = |catalog: &str| {
        if !catalog.is_empty() && !change.catalogs.iter().any(|known| known == catalog) {
            change.catalogs.push(catalog.to_owned());
        }
    };
    for hint in hints.iter().take(count) {
        match hint {
            StructureHint::None => (),
            StructureHint::Catalogs(catalogs) => {
                if postgresql {
                    if let Some(catalog) = actual_catalog {
                        add_catalog(catalog);
                    }
                } else {
                    for catalog in catalogs {
                        add_catalog(catalog);
                    }
                }
            }
            StructureHint::Objects(targets) => {
                for target in targets.iter().filter(|target| !target.catalog.is_empty()) {
                    let schema = target.schema.as_deref().unwrap_or_default();
                    if postgresql
                        && (Some(target.catalog.as_str()) != actual_catalog || schema.is_empty())
                    {
                        if let Some(catalog) = actual_catalog {
                            add_catalog(catalog);
                        }
                        continue;
                    }
                    let kind = match target.kind {
                        StructureKind::Table => ObjectKind::Table,
                        StructureKind::View => ObjectKind::View,
                    };
                    let object = ObjectRef {
                        catalog: target.catalog.clone(),
                        schema: schema.to_owned(),
                        kind: kind as i32,
                        name: target.name.clone(),
                        ..Default::default()
                    };
                    if !change.views_in_catalogs.contains(&target.catalog) {
                        change.views_in_catalogs.push(target.catalog.clone());
                    }
                    if !change.objects.contains(&object) {
                        change.objects.push(object);
                    }
                }
            }
        }
    }
    change
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::assist::Lookup;
    use sqarvo_sql_analysis::{Profile, Relation};

    fn fields(catalog: &str, name: &str) -> Lookup {
        Lookup::new(
            Scope::Fields {
                relations: vec![Relation {
                    catalog: Some(catalog.to_owned()),
                    name: name.to_owned(),
                    alias: None,
                }],
                dotted: false,
                profile: Profile::MariaDefault,
            },
            "",
        )
    }

    #[test]
    fn view_preview_invalidation_uses_verified_table_sources() {
        let table = ObjectRef {
            catalog: "north".to_owned(),
            name: "supply".to_owned(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        };
        let sources = ["SUPPLY".to_owned()];
        let change = Change {
            objects: vec![table.clone()],
            ..Default::default()
        };
        assert!(change.affects_view_data_preview("north", Some(&sources), true));
        assert!(!change.affects_view_data_preview("north", Some(&sources), false));
        assert!(!change.affects_view_data_preview("south", None, true));
        assert!(!change.affects_view_data_preview("north", Some(&[]), true));
        assert!(change.affects_view_data_preview("north", None, true));

        let change = Change {
            objects: vec![ObjectRef {
                kind: ObjectKind::View as i32,
                ..table
            }],
            ..Default::default()
        };
        assert!(!change.affects_view_data_preview("north", Some(&sources), true));

        let change = Change {
            catalogs: vec!["north".to_owned()],
            ..Default::default()
        };
        assert!(change.affects_view_data_preview("north", Some(&sources), false));
    }

    #[test]
    fn completion_invalidation_respects_qualified_relations_and_view_dependencies() {
        let table = |catalog: &str, name: &str| ObjectRef {
            catalog: catalog.to_owned(),
            name: name.to_owned(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        };
        let change = Change {
            objects: vec![table("north", "supply")],
            views_in_catalogs: vec!["north".to_owned()],
            ..Default::default()
        };
        assert!(change.affects_completion("south", &fields("north", "supply"), None, None));
        assert!(!change.affects_completion("north", &fields("south", "supply"), None, None));
        assert!(!change.affects_completion(
            "north",
            &fields("north", "peer"),
            Some(&[table("north", "peer")]),
            None,
        ));
        let view = ObjectRef {
            kind: ObjectKind::View as i32,
            ..table("north", "peer")
        };
        assert!(change.affects_completion("north", &fields("north", "peer"), Some(&[view]), None));
    }

    #[test]
    fn sql_server_lexical_invalidation_covers_case_variants_in_both_scope_levels() {
        use sqarvo_sql_analysis::structure::StructureTarget;
        let hints = [StructureHint::Objects(vec![StructureTarget {
            catalog: "Main".to_owned(),
            schema: Some("Sales".to_owned()),
            name: "Current".to_owned(),
            kind: StructureKind::Table,
        }])];
        let change = query_structure_change(
            crate::backend::database_scope::SQL_SERVER,
            Some("Main"),
            &hints,
            1,
        );
        let scope = |catalog: &str, schema: &str| ObjectRef {
            session_id: "verified-browse-session".to_owned(),
            kind: ObjectKind::Schema as i32,
            catalog: catalog.to_owned(),
            name: schema.to_owned(),
            ..Default::default()
        };
        let exact = scope("Main", "Sales");
        let variant = scope("main", "sales");
        for listed in [&exact, &variant] {
            assert!(change.affects_sql_server_scope(listed, &[ObjectKind::Table]));
        }
        assert!(!change.affects_sql_server_scope(&exact, &[ObjectKind::View]));
        assert!(!change.affects_sql_server_scope(&scope("Other", "Sales"), &[ObjectKind::Table]));
        assert!(!change.affects_sql_server_scope(&scope("Main", "Other"), &[ObjectKind::Table]));
        assert!(!crate::object_commands::scope_covers(&exact, &variant));
        assert!(!crate::object_commands::scope_covers(
            &exact,
            &ObjectRef {
                session_id: "different-session".to_owned(),
                ..exact.clone()
            }
        ));
    }

    #[test]
    fn sql_server_completion_qualifiers_are_schemas_in_the_current_database() {
        let target = ObjectRef {
            catalog: "current".to_owned(),
            schema: "Sales".to_owned(),
            name: "invoice".to_owned(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        };
        let exact = Change {
            objects: vec![target.clone()],
            sql_names: true,
            ..Default::default()
        };
        let objects = Lookup::new(Scope::Objects(Some("sales".to_owned())), "inv");
        let other_schema = Lookup::new(Scope::Objects(Some("other".to_owned())), "inv");
        let dbo = Lookup::new(Scope::Objects(None), "inv");
        let driver = Some(crate::backend::database_scope::SQL_SERVER);
        assert!(exact.affects_completion("current", &objects, None, driver));
        assert!(!exact.affects_completion("other", &objects, None, driver));
        assert!(!exact.affects_completion("current", &other_schema, None, driver));
        assert!(!exact.affects_completion("current", &dbo, None, driver));
        assert!(exact.affects_completion("current", &fields("sales", "invoice"), None, driver));
        assert!(!exact.affects_completion("other", &fields("sales", "invoice"), None, driver));
        let broad = Change {
            catalogs: vec![target.catalog],
            ..Default::default()
        };
        assert!(broad.affects_completion("current", &objects, None, driver));
        assert!(!broad.affects_completion("other", &objects, None, driver));
    }

    #[test]
    fn postgresql_ddl_refresh_keeps_the_physical_database_and_qualified_schema() {
        use sqarvo_sql_analysis::structure::StructureTarget;
        let target = |catalog: &str| StructureTarget {
            catalog: catalog.into(),
            schema: Some("Sales".into()),
            kind: StructureKind::Table,
            name: "Orders".into(),
        };
        let hints = [
            StructureHint::Objects(vec![target("Connected.Database")]),
            StructureHint::Objects(vec![target("Sales")]),
        ];
        let precise = query_structure_change("postgresql", Some("Connected.Database"), &hints, 1);
        assert!(precise.catalogs.is_empty());
        let [object] = precise.objects.as_slice() else {
            panic!("one exact target expected");
        };
        assert_eq!(
            (
                object.catalog.as_str(),
                object.schema.as_str(),
                object.name.as_str()
            ),
            ("Connected.Database", "Sales", "Orders")
        );
        assert!(!precise.matches(&ObjectRef {
            schema: "sales".into(),
            ..object.clone()
        }));
        assert!(!precise.matches(&ObjectRef {
            catalog: "Sales".into(),
            ..object.clone()
        }));
        let driver = Some("postgresql");
        let objects = |schema: &str| Lookup::new(Scope::Objects(Some(schema.into())), "Or");
        let fields = Lookup::new(
            Scope::Fields {
                relations: vec![sqarvo_sql_analysis::Relation {
                    catalog: Some("Sales".into()),
                    name: "Orders".into(),
                    alias: None,
                }],
                dotted: false,
                profile: sqarvo_sql_analysis::Profile::PostgreSql,
            },
            "",
        );
        assert!(precise.affects_completion("Connected.Database", &objects("Sales"), None, driver));
        assert!(precise.affects_completion("Connected.Database", &fields, None, driver));
        assert!(!precise.affects_completion("Connected.Database", &objects("sales"), None, driver));
        assert!(!precise.affects_completion("Other.Database", &fields, None, driver));
        let broad = query_structure_change("postgresql", Some("Connected.Database"), &hints, 2);
        assert_eq!(broad.catalogs, ["Connected.Database"]);
        let unknown = query_structure_change("postgresql", None, &hints, 2);
        assert!(unknown.catalogs.is_empty());
        assert!(unknown.objects.is_empty());
    }
}
