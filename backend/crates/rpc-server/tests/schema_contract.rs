//! Additive v1 shape and ownership fields of the structure RPC contract.

use prost::Message;
use prost_types::{
    FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use sqarvo_rpc_server::PROTOCOL_VERSION;

#[test]
fn schema_contract_is_additive_and_apply_has_no_sql_field() {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/sqarvo-descriptor.bin"));
    let descriptor = FileDescriptorSet::decode(bytes.as_slice()).unwrap();
    assert_eq!(PROTOCOL_VERSION, "v1");
    let file = descriptor
        .file
        .iter()
        .find(|file| file.name() == "services/v1/schema.proto")
        .unwrap();
    assert_eq!(file.package(), "sqarvo.services.v1");
    let service = &file.service[0];
    assert_eq!(service.name(), "SchemaService");
    assert_eq!(
        service
            .method
            .iter()
            .map(prost_types::MethodDescriptorProto::name)
            .collect::<Vec<_>>(),
        [
            "ReadSnapshot",
            "PreviewPlan",
            "ApplyPlan",
            "GetOperation",
            "ListUnsettledOperations",
            "InspectRecovery",
            "ResolveRecovery",
            "GetFieldCapabilities",
            "PrepareSave",
        ]
    );
    assert!(
        service
            .method
            .iter()
            .all(|method| !method.client_streaming() && !method.server_streaming())
    );
    assert_eq!(
        service.method[2].output_type(),
        ".sqarvo.services.v1.SchemaOperation"
    );
    let prepare = file
        .message_type
        .iter()
        .find(|message| message.name() == "PrepareSaveRequest")
        .unwrap();
    assert_eq!(prepare.field.len(), 1);
    assert_eq!(prepare.field[0].name(), "session_id");

    let local_structure = file
        .message_type
        .iter()
        .find(|msg| msg.name() == "SchemaFieldCapabilities")
        .unwrap()
        .field
        .iter()
        .find(|field| field.name() == "structure_capabilities")
        .unwrap();
    assert_eq!(local_structure.number(), 4);
    assert_eq!(local_structure.label(), Label::Repeated);
    assert_eq!(local_structure.r#type(), Type::String);

    let apply = file
        .message_type
        .iter()
        .find(|msg| msg.name() == "ApplyPlanRequest")
        .unwrap();
    assert_eq!(
        apply
            .field
            .iter()
            .map(|f| (f.number(), f.name()))
            .collect::<Vec<_>>(),
        [
            (1, "session_id"),
            (2, "plan_id"),
            (3, "operation_id"),
            (4, "revision")
        ]
    );
    let connect = descriptor
        .file
        .iter()
        .flat_map(|file| &file.message_type)
        .find(|msg| msg.name() == "ConnectRequest")
        .unwrap();
    assert_eq!(
        connect
            .field
            .iter()
            .map(|f| (f.number(), f.name()))
            .collect::<Vec<_>>(),
        [(1, "params"), (2, "display_name"), (3, "schema_binding")]
    );
    assert_eq!(connect.field[2].r#type(), Type::Message);
    assert_eq!(
        connect.field[2].type_name(),
        ".sqarvo.services.v1.SchemaSessionBinding"
    );
}

#[test]
fn identity_observation_is_optional_and_additive() {
    let descriptor = FileDescriptorSet::decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/sqarvo-descriptor.bin")).as_slice(),
    )
    .unwrap();
    let file = descriptor
        .file
        .iter()
        .find(|file| file.name() == "services/v1/schema.proto")
        .unwrap();
    let snapshot = file
        .message_type
        .iter()
        .find(|msg| msg.name() == "ReadSnapshotResponse")
        .unwrap();
    let capabilities = snapshot
        .field
        .iter()
        .find(|f| f.name() == "field_capabilities")
        .unwrap();
    assert_eq!(capabilities.number(), 14);
    assert_eq!(
        capabilities.type_name(),
        ".sqarvo.services.v1.SchemaFieldCapabilities"
    );
    let recovery = file
        .message_type
        .iter()
        .find(|m| m.name() == "SchemaRecoveryEvidence")
        .unwrap();
    for (message, number) in [(snapshot, 15), (recovery, 4)] {
        let evidence = message
            .field
            .iter()
            .find(|field| field.name() == "identity_evidence")
            .unwrap();
        assert_eq!(evidence.number(), number);
        assert!(evidence.proto3_optional());
        assert_eq!(evidence.r#type(), Type::String);
    }
}
