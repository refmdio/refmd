//! Structure-aware fuzzing of `channel_wire` JSON and Phoenix `Payload` parsers.

use phoenix_channel_runtime::Payload;
use proptest::prelude::*;

use crate::channel_wire::{
    binary, decode_id, format_link_error, json_payload, parse_auth_methods, parse_devices_online,
    parse_federated_invite_received, parse_invitation_accepted, parse_invitations_waiting,
    parse_link_info, parse_server_info, parse_trash_state, reply_binary, workspace_list,
};

fn arbitrary_json_value() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i64>().prop_map(|n| serde_json::Value::Number(n.into())),
        any::<u64>().prop_map(|n| serde_json::Value::Number(n.into())),
        any::<String>().prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(3, 32, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
            prop::collection::btree_map(
                prop_oneof![
                    Just("workspaces".to_owned()),
                    Just("level".to_owned()),
                    Just("expires".to_owned()),
                    Just("trashed".to_owned()),
                    Just("resource".to_owned()),
                    Just("by".to_owned()),
                    Just("full".to_owned()),
                    Just("count".to_owned()),
                    Just("email".to_owned()),
                    Just("account".to_owned()),
                    Just("workspace".to_owned()),
                    Just("invitation".to_owned()),
                    Just("retention".to_owned()),
                    Just("limits".to_owned()),
                    Just("capabilities".to_owned()),
                    Just("federation_enabled".to_owned()),
                    Just("server_name".to_owned()),
                    Just("passkeys".to_owned()),
                    Just("error".to_owned()),
                    any::<String>(),
                ],
                inner,
                0..6,
            )
            .prop_map(|map| serde_json::Value::Object(map.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Fuzzes all `channel_wire::*` JSON and Phoenix `Payload` parsers.
    #[test]
    fn fuzz_channel_wire_parsers(
        json in arbitrary_json_value(),
        raw_bytes in prop::collection::vec(any::<u8>(), 0..256),
        text in "(?s).{0,128}",
        status in any::<u16>(),
    ) {
        let _ = decode_id(&text);
        let _ = workspace_list(&json);
        let _ = parse_link_info(&json);
        let _ = parse_server_info(&json);
        let _ = parse_auth_methods(&json);
        let _ = format_link_error(status, Some(&json));
        let _ = format_link_error(status, None);

        let payloads = [
            Payload::Json(json.clone()),
            Payload::Binary(raw_bytes.clone()),
            Payload::Reply {
                status: "ok".to_owned(),
                response: Box::new(Payload::Json(json)),
            },
            Payload::Reply {
                status: "error".to_owned(),
                response: Box::new(Payload::Binary(raw_bytes)),
            },
        ];

        for payload in &payloads {
            let _ = binary(payload);
            let _ = reply_binary(payload);
            let _ = json_payload(payload);
            let _ = parse_trash_state(payload);
            let _ = parse_devices_online(payload);
            let _ = parse_invitations_waiting(payload);
            let _ = parse_invitation_accepted(payload);
            let _ = parse_federated_invite_received(payload);
        }
    }
}
