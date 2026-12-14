//! SQL Server metadata routing through its Database → Schema → object SPI.

use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::{
    NameMatch, ObjectFilter, ObjectKind, ObjectNode, ObjectRef, PageRequest, QualifiedName,
    metadata::MetadataRead,
};

pub(crate) fn applies(handle: &SessionHandle) -> bool {
    handle.summary().driver_id.as_str() == crate::policy::sqlserver::DRIVER_ID
}

pub(crate) fn database_ref(handle: &SessionHandle, database: &str) -> ObjectRef {
    ObjectRef {
        session_id: handle.summary().session_id,
        qualified_name: QualifiedName::new(Some(database.to_owned()), None, database),
        kind: ObjectKind::Catalog,
    }
}

fn object_ref(handle: &SessionHandle, node: ObjectNode) -> ObjectRef {
    ObjectRef {
        session_id: handle.summary().session_id,
        qualified_name: node.qualified_name,
        kind: node.kind,
    }
}

pub(super) fn table_filter(name: Option<&str>) -> ObjectFilter {
    ObjectFilter {
        name: name.map(|name| NameMatch::Exact(name.to_owned())),
        kinds: vec![ObjectKind::Table, ObjectKind::View],
    }
}

pub(super) async fn schema_ref(
    handle: &SessionHandle,
    database: &str,
    schema: Option<&str>,
    read: &MetadataRead,
) -> Result<ObjectRef> {
    let schema = schema.ok_or_else(|| Error::invalid_argument(
        ErrorCode::MCP_INVALID_ARGUMENT,
        "SQL Server requires a schema. Discover schemas with database://{alias}/{database}/schema",
    ))?;
    let filter = ObjectFilter {
        name: Some(NameMatch::Exact(schema.to_owned())),
        kinds: vec![ObjectKind::Schema],
    };
    resolve(handle, database_ref(handle, database), &filter, read).await
}

pub(crate) async fn table_ref(
    handle: &SessionHandle,
    database: &str,
    schema: Option<&str>,
    table: &str,
    read: &MetadataRead,
) -> Result<ObjectRef> {
    let parent = schema_ref(handle, database, schema, read).await?;
    resolve(handle, parent, &table_filter(Some(table)), read).await
}

async fn resolve(
    handle: &SessionHandle,
    parent: ObjectRef,
    filter: &ObjectFilter,
    read: &MetadataRead,
) -> Result<ObjectRef> {
    let page = handle
        .list_children_for_read(
            Some(parent),
            filter,
            &PageRequest {
                page_size: 1,
                page_token: None,
            },
            read,
        )
        .await?;
    match page.items.into_iter().next() {
        Some(node) => Ok(object_ref(handle, node)),
        None => Err(Error::not_found(
            ErrorCode::METADATA_OBJECT_NOT_FOUND,
            "The SQL Server schema or object does not exist or is not visible",
        )),
    }
}

/// Keep the driver's scope-bound continuation for each row so a response-size
/// cutoff can resume precisely after the last emitted object.
pub(super) async fn schema_page(
    handle: &SessionHandle,
    parent: ObjectRef,
    request: sqarvo_driver_api::metadata::SchemaObjectPage,
    read: &MetadataRead,
) -> Result<Vec<(ObjectNode, Option<String>)>> {
    let name = match request.tables.as_slice() {
        [] => None,
        [name] => Some(name.as_str()),
        _ => {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                "SQL Server schema pages support one exact table filter per request",
            ));
        }
    };
    let filter = if parent.kind == ObjectKind::Catalog {
        ObjectFilter::none()
    } else {
        table_filter(name)
    };
    let mut next = request.after;
    let mut rows = Vec::new();
    for _ in 0..request.limit.saturating_sub(1) {
        if read.is_cancelled() {
            return Err(Error::new(
                ErrorCode::QUERY_CANCELLED,
                sqarvo_common::ErrorCategory::Cancelled,
                "Metadata read canceled",
            ));
        }
        let page = handle
            .list_children_for_read(
                Some(parent.clone()),
                &filter,
                &PageRequest {
                    page_size: 1,
                    page_token: next,
                },
                read,
            )
            .await?;
        let Some(node) = page.items.into_iter().next() else {
            break;
        };
        if name.is_some_and(|name| name != node.qualified_name.name) {
            break;
        }
        next = page.next_page_token;
        rows.push((node, next.clone()));
        if next.is_none() {
            break;
        }
    }
    Ok(rows)
}
