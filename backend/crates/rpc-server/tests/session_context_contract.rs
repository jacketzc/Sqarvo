//! Session-context SQL mode uses additive Protobuf presence.

use prost::Message as _;
use prost_types::FileDescriptorSet;
use prost_types::field_descriptor_proto::Type;
use sqarvo_rpc_server::proto::services::v1::GetSessionContextResponse;

#[test]
fn sql_mode_presence_keeps_legacy_context_compatible() {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/sqarvo-descriptor.bin"));
    let descriptor = FileDescriptorSet::decode(bytes.as_slice()).expect("generated descriptor");
    let context = descriptor
        .file
        .iter()
        .find(|file| file.name() == "services/v1/connection.proto")
        .and_then(|file| {
            file.message_type
                .iter()
                .find(|message| message.name() == "GetSessionContextResponse")
        })
        .expect("session context declaration");
    assert_eq!(
        context
            .field
            .iter()
            .map(|field| (field.number(), field.name()))
            .collect::<Vec<_>>(),
        [
            (1, "session_id"),
            (2, "driver_id"),
            (3, "default_catalog"),
            (4, "catalog_kind"),
            (5, "sql_mode"),
            (6, "transaction_open")
        ]
    );
    let mode = &context.field[4];
    assert_eq!(mode.r#type(), Type::String);
    assert!(mode.proto3_optional());
    let transaction = &context.field[5];
    assert_eq!(transaction.r#type(), Type::Bool);
    assert!(transaction.proto3_optional());

    for (sql_mode, transaction_open) in [
        (None, None),
        (Some(String::new()), Some(false)),
        (Some("NO_BACKSLASH_ESCAPES".to_owned()), Some(true)),
    ] {
        let response = GetSessionContextResponse {
            sql_mode: sql_mode.clone(),
            transaction_open,
            ..GetSessionContextResponse::default()
        };
        let encoded = response.encode_to_vec();
        let decoded =
            GetSessionContextResponse::decode(encoded.as_slice()).expect("context wire round-trip");
        assert_eq!(decoded.sql_mode, sql_mode);
        assert_eq!(decoded.transaction_open, transaction_open);
    }
}
