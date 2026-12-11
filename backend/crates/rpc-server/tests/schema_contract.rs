//! Additive v1 shape and ownership fields of the structure RPC contract.

use prost::Message;
use prost_types::{
    FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use sqarvo_rpc_server::PROTOCOL_VERSION;

fn assert_step_concurrency(file: &prost_types::FileDescriptorProto) {
    let protection = file
        .message_type
        .iter()
        .find(|msg| msg.name() == "SchemaPlanStep")
        .unwrap()
        .field
        .iter()
        .find(|field| field.name() == "concurrency_protection")
        .unwrap();
    assert_eq!(protection.number(), 8);
    assert_eq!(protection.r#type(), Type::Enum);
    assert_eq!(
        protection.type_name(),
        ".sqarvo.services.v1.SchemaConcurrencyProtection"
    );
}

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
            "PreviewViewData",
            "CancelViewPreview",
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

    assert_step_concurrency(file);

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
fn session_profile_binding_purpose_is_additive() {
    let descriptor = FileDescriptorSet::decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/sqarvo-descriptor.bin")).as_slice(),
    )
    .unwrap();
    let file = descriptor
        .file
        .iter()
        .find(|file| file.name() == "services/v1/schema.proto")
        .unwrap();
    let purpose = file
        .enum_type
        .iter()
        .find(|value| value.name() == "SchemaSessionPurpose")
        .unwrap();
    assert_eq!(
        purpose
            .value
            .iter()
            .map(|value| (value.number(), value.name()))
            .collect::<Vec<_>>(),
        [
            (0, "SCHEMA_SESSION_PURPOSE_UNSPECIFIED"),
            (1, "SCHEMA_SESSION_PURPOSE_STRUCTURE"),
            (2, "SCHEMA_SESSION_PURPOSE_PROFILE"),
        ]
    );
}

#[test]
fn legacy_schema_wire_paths_are_deprecated() {
    let descriptor = FileDescriptorSet::decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/sqarvo-descriptor.bin")).as_slice(),
    )
    .unwrap();
    let service = descriptor
        .file
        .iter()
        .find(|file| file.name() == "services/v1/schema.proto")
        .unwrap()
        .service
        .first()
        .unwrap();
    let deprecated = service
        .method
        .iter()
        .filter(|method| {
            method
                .options
                .as_ref()
                .is_some_and(prost_types::MethodOptions::deprecated)
        })
        .map(prost_types::MethodDescriptorProto::name)
        .collect::<Vec<_>>();
    assert_eq!(
        deprecated,
        ["InspectRecovery", "ResolveRecovery", "PrepareSave"]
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
    for (message, name, number) in [
        (snapshot, "identity_evidence", 15),
        (recovery, "identity_evidence", 4),
        (snapshot, "creation_evidence", 17),
        (recovery, "creation_evidence", 5),
    ] {
        let evidence = message
            .field
            .iter()
            .find(|field| field.name() == name)
            .unwrap();
        assert_eq!(evidence.number(), number);
        assert!(evidence.proto3_optional());
        assert_eq!(evidence.r#type(), Type::String);
    }
    let view_query = snapshot
        .field
        .iter()
        .find(|field| field.name() == "view_query")
        .unwrap();
    assert_eq!(view_query.number(), 16);
    assert!(view_query.proto3_optional());
    assert_eq!(view_query.r#type(), Type::String);
    let draft = file
        .message_type
        .iter()
        .find(|message| message.name() == "SchemaDraftStep")
        .unwrap();
    for (name, number, kind) in [
        ("create_view", 10, Type::String),
        ("alter_view", 11, Type::String),
        ("drop_view", 12, Type::Message),
    ] {
        let field = draft
            .field
            .iter()
            .find(|field| field.name() == name)
            .unwrap();
        assert_eq!(field.number(), number);
        assert_eq!(field.r#type(), kind);
        assert_eq!(field.oneof_index, Some(0));
    }
}
