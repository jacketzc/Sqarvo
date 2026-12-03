//! The designer's read-only access to authenticated SchemaService.

use std::time::Duration;

use super::client::BackendClient;
use crate::l10n;
use crate::proto::services::v1::{
    GetFieldCapabilitiesRequest, ReadSnapshotRequest, ReadSnapshotResponse, SchemaFieldCapabilities,
};

#[derive(Debug)]
pub(crate) enum Read {
    Snapshot {
        tab_id: String,
        request: ReadSnapshotRequest,
    },
    Capabilities(GetFieldCapabilitiesRequest),
}

#[derive(Debug)]
pub(crate) enum Response {
    Snapshot(Box<ReadSnapshotResponse>),
    Capabilities(SchemaFieldCapabilities),
}

pub(crate) async fn read(client: &BackendClient, read: Read) -> Result<Response, String> {
    let mut schema = client
        .schema_service()
        .map_err(|_| l10n::t("table_design.disconnected").to_owned())?;
    let result = tokio::time::timeout(Duration::from_secs(6), async {
        match read {
            Read::Snapshot { request, .. } => {
                eprintln!("[db-rpc] ReadSnapshot");
                schema
                    .read_snapshot(request)
                    .await
                    .map(|result| Response::Snapshot(Box::new(result.into_inner())))
            }
            Read::Capabilities(request) => {
                eprintln!("[db-rpc] GetFieldCapabilities");
                schema
                    .get_field_capabilities(request)
                    .await
                    .map(|result| Response::Capabilities(result.into_inner()))
            }
        }
    })
    .await
    .map_err(|_| l10n::t("table_design.read_timeout").to_owned())?;
    result.map_err(|status| {
        l10n::tf(
            "table_design.rpc_failed",
            &[("code", status.code().to_string())],
        )
    })
}
