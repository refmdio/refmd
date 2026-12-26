use proptest::prelude::*;
use refmd_model::fuzzy::{Query, fuzzy_match, highlight_ranges};
use refmd_model::theme_package::{
    classify_theme_entry, is_theme_font_signature, is_valid_theme_id,
};
use refmd_model::util::{
    decode_bytes, decode_id, encode_bytes, encode_id, is_federated_handle,
    is_password_protected_share_url, is_valid_handle_localpart, is_valid_server_name,
    sanitize_export_name, sanitize_file_name, splice,
};
use refmd_model::{
    BusMessage, Call, IncomingBusMessage, PresenceSender, Reply, Request, Start, Status,
    TabMessage, WorkerMessage, decode_wire,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn fuzzy_query_and_matching_never_panic(
        raw_query in ".{0,64}",
        text in ".{0,128}",
        field2 in ".{0,64}",
        positions in proptest::collection::vec(0usize..160, 0..32),
    ) {
        let q = Query::parse(&raw_query);
        let qi = Query::parse_case_insensitive(&raw_query);
        if let Some(m) = q.match_text(&text) {
            let ranges = highlight_ranges(&text, &m.positions);
            for r in ranges {
                prop_assert!(r.start <= r.end && r.end <= text.len());
                prop_assert!(text.is_char_boundary(r.start));
                prop_assert!(text.is_char_boundary(r.end));
            }
        }
        let _ = qi.match_text(&text);
        let _ = q.match_fields(&[(&text, 10), (&field2, 5)]);
        let _ = qi.match_fields(&[(&text, 10), (&field2, 5)]);
        let _ = fuzzy_match(&raw_query, &text);
        let ranges = highlight_ranges(&text, &positions);
        for r in ranges {
            prop_assert!(r.start <= r.end && r.end <= text.len());
            prop_assert!(text.is_char_boundary(r.start));
            prop_assert!(text.is_char_boundary(r.end));
        }
    }

    #[test]
    fn theme_package_classifiers_never_panic(
        path in ".{0,128}",
        data in proptest::collection::vec(any::<u8>(), 0..64),
        id in ".{0,64}",
    ) {
        let _ = classify_theme_entry(&path);
        let _ = is_theme_font_signature(&data);
        let _ = is_valid_theme_id(&id);
    }

    #[test]
    fn util_codecs_sanitizers_and_validators_never_panic(
        id_bytes in any::<[u8; 16]>(),
        raw_bytes in proptest::collection::vec(any::<u8>(), 0..64),
        a in ".{0,128}",
        b in ".{0,128}",
    ) {
        prop_assert_eq!(decode_id(&encode_id(&id_bytes)), Some(id_bytes));
        prop_assert_eq!(decode_bytes(&encode_bytes(&raw_bytes)), Some(raw_bytes));
        let _ = decode_id(&a);
        let _ = decode_bytes(&a);

        let exp = sanitize_export_name(&a);
        prop_assert!(!exp.is_empty());
        let file = sanitize_file_name(&a, "fallback");
        prop_assert!(!file.is_empty());

        if let Some((start, delete_len, insert)) = splice(&a, &b) {
            prop_assert!(start <= a.len());
            prop_assert!(start + delete_len <= a.len());
            prop_assert!(a.is_char_boundary(start));
            prop_assert!(a.is_char_boundary(start + delete_len));
            let mut reconstructed = String::new();
            reconstructed.push_str(&a[..start]);
            reconstructed.push_str(insert);
            reconstructed.push_str(&a[start + delete_len..]);
            prop_assert_eq!(reconstructed, b);
        } else {
            prop_assert_eq!(&a, &b);
        }

        let _ = is_password_protected_share_url(&a);
        let _ = is_valid_server_name(a.as_bytes());
        let _ = is_valid_handle_localpart(&a);
        let _ = is_federated_handle(&a);
    }

    #[test]
    fn web_api_rpc_json_deserializers_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let _ = serde_json::from_slice::<Request>(&bytes);
        let _ = serde_json::from_slice::<Call>(&bytes);
        let _ = serde_json::from_slice::<WorkerMessage>(&bytes);
        let _ = serde_json::from_slice::<Reply>(&bytes);
        let _ = serde_json::from_slice::<PresenceSender>(&bytes);
        let _ = serde_json::from_slice::<BusMessage>(&bytes);
        let _ = serde_json::from_slice::<IncomingBusMessage>(&bytes);
        let _ = serde_json::from_slice::<TabMessage>(&bytes);
        let _ = serde_json::from_slice::<Start>(&bytes);
        let _ = serde_json::from_slice::<Status>(&bytes);
    }

    #[test]
    fn web_api_rpc_postcard_deserializers_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let _ = decode_wire::<Request>(&bytes);
        let _ = decode_wire::<Call>(&bytes);
        let _ = decode_wire::<WorkerMessage>(&bytes);
        let _ = decode_wire::<Reply>(&bytes);
        let _ = decode_wire::<PresenceSender>(&bytes);
        let _ = decode_wire::<BusMessage>(&bytes);
        let _ = decode_wire::<IncomingBusMessage>(&bytes);
        let _ = decode_wire::<TabMessage>(&bytes);
        let _ = decode_wire::<Start>(&bytes);
        let _ = decode_wire::<Status>(&bytes);
    }

    #[test]
    fn web_api_rpc_structured_json_never_panics(
        tag in "[a-z_]{1,24}",
        id in any::<u32>(),
        field in ".{0,64}",
    ) {
        let req = serde_json::json!({
            "id": id,
            "call": { "method": tag, "workspace": field }
        });
        let req_bytes = serde_json::to_vec(&req).unwrap();
        let _ = serde_json::from_slice::<Request>(&req_bytes);

        let msg = serde_json::json!({
            "kind": tag,
            "id": id,
            "message": field,
        });
        let msg_bytes = serde_json::to_vec(&msg).unwrap();
        let _ = serde_json::from_slice::<WorkerMessage>(&msg_bytes);
    }
}
