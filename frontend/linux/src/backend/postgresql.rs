//! PostgreSQL binds a connection to one physical Database for its entire lifetime.

use crate::backend::{
    client::BackendClient,
    connection::{ConnectionFailure, SessionOpen},
    query::CatalogKind,
};
use crate::proto::services::v1::{ConnectionParams, ObjectKind, ObjectRef};

pub(crate) const DRIVER_ID: &str = "postgresql";

/// A Database name from discovery or a fully qualified Schema/object reference.
pub(crate) fn database(reference: &ObjectRef) -> Option<&str> {
    if reference.catalog.is_empty() {
        return (reference.kind == ObjectKind::Catalog as i32 && !reference.name.is_empty())
            .then_some(reference.name.as_str());
    }
    Some(&reference.catalog)
}

pub(crate) fn schema_node(reference: &ObjectRef) -> bool {
    reference.kind == ObjectKind::Schema as i32
        && !reference.catalog.is_empty()
        && !reference.name.is_empty()
        && reference.schema.is_empty()
}

pub(crate) fn params_for_database(
    mut params: ConnectionParams,
    database: Option<&str>,
) -> ConnectionParams {
    if params.driver_id == DRIVER_ID
        && let Some(database) = database
    {
        params.database = database.to_owned();
    }
    params
}

/// A scoped metadata result must have the same session and complete Schema path.
pub(crate) fn scoped_object(parent: &ObjectRef, object: &ObjectRef) -> bool {
    let schema = if parent.kind == ObjectKind::Schema as i32 {
        if !schema_node(parent) {
            return false;
        }
        &parent.name
    } else {
        &parent.schema
    };
    !parent.session_id.is_empty()
        && !parent.catalog.is_empty()
        && !schema.is_empty()
        && !object.name.is_empty()
        && object.session_id == parent.session_id
        && object.catalog == parent.catalog
        && &object.schema == schema
}

pub(crate) fn scope_mismatch() -> crate::backend::metadata::MetadataError {
    crate::backend::metadata::MetadataError::Other {
        code: "postgresql.object_scope_mismatch".to_owned(),
        message: crate::l10n::t("object_tree.target_unavailable").to_owned(),
    }
}

/// Before handing a session to browsing or a tab, check the server's actual
/// Database. A successful Connect alone does not prove that the route is correct.
pub(crate) async fn verify_database(
    client: &BackendClient,
    params: &ConnectionParams,
    opened: &SessionOpen,
) -> Result<Option<String>, ConnectionFailure> {
    if params.driver_id != DRIVER_ID && opened.driver_id != DRIVER_ID {
        return Ok(None);
    }
    if params.driver_id == opened.driver_id
        && let Ok(context) = client.session_context(&opened.session_id).await
        && context.session_id == opened.session_id
        && context.driver_id == DRIVER_ID
        && context.catalog_kind == CatalogKind::Database
        && let Some(database) = context.default_catalog
        && (params.database.is_empty() || params.database == database)
    {
        return Ok(Some(database));
    }
    Err(ConnectionFailure::Other {
        code: "postgresql.database_unverified".to_owned(),
        message: crate::l10n::t("object_tree.database_unverified").to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgresql_schema_parent_uses_name_and_object_uses_schema() {
        let parent = ObjectRef {
            session_id: "peer-session".into(),
            kind: ObjectKind::Schema as i32,
            catalog: "peer".into(),
            name: "Sales".into(),
            ..Default::default()
        };
        let object = ObjectRef {
            kind: ObjectKind::View as i32,
            schema: "Sales".into(),
            name: "orders".into(),
            ..parent.clone()
        };
        assert!(scoped_object(&parent, &object));
        for unrelated in [
            ObjectRef {
                schema: "sales".into(),
                ..object.clone()
            },
            ObjectRef {
                catalog: "primary".into(),
                ..object.clone()
            },
            ObjectRef {
                session_id: "stale-session".into(),
                ..object
            },
        ] {
            assert!(!scoped_object(&parent, &unrelated));
        }
    }

    #[test]
    fn routes_use_the_catalog_verbatim_and_preserve_saved_connection_parameters() {
        let object = ObjectRef {
            catalog: "Other.DB".into(),
            schema: "same".into(),
            name: "same".into(),
            kind: ObjectKind::Table as i32,
            ..Default::default()
        };
        assert_eq!(database(&object), Some("Other.DB"));
        assert_eq!(
            database(&ObjectRef {
                catalog: String::new(),
                ..object
            }),
            None
        );
        let params = ConnectionParams {
            driver_id: DRIVER_ID.into(),
            database: "first".into(),
            credential_ref: "credential-reference".into(),
            tls_server_name: "host.example".into(),
            ..Default::default()
        };
        assert_eq!(
            params_for_database(params.clone(), Some("Other.DB")),
            ConnectionParams {
                database: "Other.DB".into(),
                ..params
            }
        );
    }
}
