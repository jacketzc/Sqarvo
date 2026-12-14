//! Bounded metadata reads for the active editor, scoped to its existing session.
use super::{
    client::BackendClient,
    metadata::{MetadataError, catalog_layer_parent, contains_filter, kind_label},
};
use crate::proto::services::v1::{ObjectKind, ObjectRef};
use sqarvo_sql_analysis::Scope;

/// Query the same prefix bucket as the user continues typing. Root pages and
/// qualified relations are always scoped to the existing tab session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub scope: Scope,
    pub stem: String,
}
impl Lookup {
    pub fn new(scope: Scope, prefix: &str) -> Self {
        let stem = if matches!(scope, Scope::Objects(_)) && prefix.chars().count() >= 2 {
            prefix.chars().take(2).collect()
        } else {
            String::new()
        };
        Self { scope, stem }
    }
}
#[derive(Clone, Debug)]
pub enum RowKind {
    Object(ObjectKind),
    Field,
    Alias,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub name: String,
    pub detail: String,
    pub qualifier: Option<String>,
    pub kind: RowKind,
}

#[derive(Clone, Debug, Default)]
pub struct Rows {
    pub candidates: Vec<Row>,
    pub relations: Vec<ObjectRef>,
}

pub async fn read(
    client: &BackendClient,
    session: &str,
    catalog: &str,
    lookup: &Lookup,
) -> Result<Rows, MetadataError> {
    let mut rows = Rows::default();
    let objects = |catalog: &str| ObjectRef {
        session_id: session.into(),
        catalog: catalog.into(),
        name: catalog.into(),
        kind: if catalog.is_empty() {
            ObjectKind::Unspecified
        } else {
            ObjectKind::Catalog
        } as i32,
        ..Default::default()
    };
    match &lookup.scope {
        Scope::Local => (),
        Scope::Objects(qualifier) => {
            let parent = objects(qualifier.as_deref().unwrap_or(catalog));
            let mut parents = vec![parent];
            if qualifier.is_none() {
                parents.push(catalog_layer_parent(session));
            }
            for parent in parents {
                let mut token = String::new();
                for _ in 0..4 {
                    let filter = super::metadata::contains_filter(&lookup.stem);
                    let page = client.list_nodes(&parent, &token, filter, session).await?;
                    rows.candidates.extend(
                        page.nodes
                            .into_iter()
                            .filter(|n| {
                                matches!(
                                    n.kind,
                                    ObjectKind::Table
                                        | ObjectKind::View
                                        | ObjectKind::Schema
                                        | ObjectKind::Catalog
                                )
                            })
                            .map(|node| {
                                // The prefix already supplies the catalog of a qualified name.
                                let container = [
                                    node.reference.catalog.as_str(),
                                    node.reference.schema.as_str(),
                                ]
                                .into_iter()
                                .filter(|part| !part.is_empty() && *part != node.display_name)
                                .collect::<Vec<_>>()
                                .join(".");
                                let kind = kind_label(node.kind);
                                let detail = if qualifier.is_some() || container.is_empty() {
                                    kind.into()
                                } else {
                                    format!("{kind} · {container}")
                                };
                                Row {
                                    name: node.display_name,
                                    detail,
                                    qualifier: None,
                                    kind: RowKind::Object(node.kind),
                                }
                            }),
                    );
                    token = page.next_page_token;
                    if token.is_empty() {
                        break;
                    }
                }
            }
        }
        Scope::Fields {
            relations,
            dotted,
            profile,
        } => {
            for r in relations.iter().take(8) {
                let parent = objects(r.catalog.as_deref().unwrap_or(catalog));
                let page = client
                    .list_nodes(
                        &parent,
                        "",
                        super::metadata::contains_filter(&r.name),
                        session,
                    )
                    .await?;
                let mut matches = page.nodes.iter().filter(|n| {
                    matches!(n.kind, ObjectKind::Table | ObjectKind::View)
                        && (n.display_name == r.name
                            || (*profile == sqarvo_sql_analysis::Profile::SQLite
                                && n.display_name.eq_ignore_ascii_case(&r.name)))
                });
                let Some(node) = matches.next() else { continue };
                if matches.next().is_some() {
                    continue;
                }
                rows.relations.push(node.reference.clone());
                let label = r.alias.as_ref().unwrap_or(&r.name);
                if !dotted && let Some(alias) = &r.alias {
                    rows.candidates.push(Row {
                        name: alias.clone(),
                        detail: format!(
                            "{} · {}",
                            crate::l10n::t("tabs.query_completion_alias"),
                            node.display_name
                        ),
                        qualifier: None,
                        kind: RowKind::Alias,
                    });
                }
                for col in client
                    .get_columns(&node.reference)
                    .await?
                    .into_iter()
                    .take(500)
                {
                    rows.candidates.push(Row {
                        name: col.name,
                        detail: if *dotted {
                            col.type_label
                        } else {
                            format!("{label} · {}", col.type_label)
                        },
                        qualifier: (!dotted && relations.len() > 1).then(|| label.clone()),
                        kind: RowKind::Field,
                    });
                }
            }
        }
    }
    Ok(rows)
}

/// Resolve a two-part SQL relation as Schema + name in the current Database.
pub async fn read_database_schema(
    client: &BackendClient,
    session: &str,
    database: &str,
    default_schema: Option<&str>,
    require_no_transaction: bool,
    lookup: &Lookup,
) -> Result<Rows, MetadataError> {
    let mut rows = Rows::default();
    if database.is_empty() {
        return Ok(rows);
    }
    let schema = |name: &str| ObjectRef {
        session_id: session.to_owned(),
        catalog: database.to_owned(),
        name: name.to_owned(),
        kind: ObjectKind::Schema as i32,
        ..Default::default()
    };
    let catalog = ObjectRef {
        session_id: session.to_owned(),
        name: database.to_owned(),
        kind: ObjectKind::Catalog as i32,
        ..Default::default()
    };
    match &lookup.scope {
        Scope::Local => {}
        Scope::Objects(qualifier) => {
            if qualifier.is_none() {
                let page = client
                    .list_schema_nodes(
                        &catalog,
                        contains_filter(&lookup.stem),
                        require_no_transaction,
                    )
                    .await?;
                rows.candidates
                    .extend(page.nodes.into_iter().filter_map(|node| {
                        let reference = &node.reference;
                        (super::database_scope::schema_node(reference)
                            && reference.catalog == database
                            && reference.session_id == session)
                            .then(|| Row {
                                name: reference.name.clone(),
                                detail: kind_label(ObjectKind::Schema).to_owned(),
                                qualifier: None,
                                kind: RowKind::Object(ObjectKind::Schema),
                            })
                    }));
            }
            // When a driver supplies a fallback, qualify its proposed objects explicitly.
            let Some(qualified_schema) = qualifier.as_deref().or(default_schema) else {
                return Ok(rows);
            };
            let parent = schema(qualified_schema);
            let page = client
                .list_schema_nodes(
                    &parent,
                    contains_filter(&lookup.stem),
                    require_no_transaction,
                )
                .await?;
            rows.candidates
                .extend(page.nodes.into_iter().filter_map(|node| {
                    schema_relation(&parent, &node.reference).then(|| Row {
                        name: node.reference.name,
                        detail: format!("{} · {}", kind_label(node.kind), parent.name),
                        qualifier: qualifier.is_none().then(|| parent.name.clone()),
                        kind: RowKind::Object(node.kind),
                    })
                }));
        }
        Scope::Fields {
            relations, dotted, ..
        } => {
            for relation in relations.iter().take(8) {
                let Some(qualifier) = relation.catalog.as_deref() else {
                    continue;
                };
                let parent = schema(qualifier);
                let page = client
                    .list_schema_nodes(
                        &parent,
                        contains_filter(&relation.name),
                        require_no_transaction,
                    )
                    .await?;
                let Some(node) = page.nodes.into_iter().find(|node| {
                    node.reference.name == relation.name
                        && schema_relation(&parent, &node.reference)
                }) else {
                    continue;
                };
                rows.relations.push(node.reference.clone());
                let label = relation.alias.as_ref().unwrap_or(&relation.name);
                let columns = client
                    .get_columns_checked(&node.reference, require_no_transaction)
                    .await?;
                rows.candidates
                    .extend(columns.into_iter().take(500).map(|column| Row {
                        name: column.name,
                        detail: format!("{label} · {}", column.type_label),
                        qualifier: (!dotted && relations.len() > 1).then(|| label.clone()),
                        kind: RowKind::Field,
                    }));
            }
        }
    }
    Ok(rows)
}

fn schema_relation(parent: &ObjectRef, object: &ObjectRef) -> bool {
    matches!(
        ObjectKind::try_from(object.kind),
        Ok(ObjectKind::Table | ObjectKind::View)
    ) && super::database_scope::scoped_object(parent, object)
}
