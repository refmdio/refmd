//! Property-based, structural-mutation, and BVA tests for `refmd-model`.

use proptest::prelude::*;
#[cfg(feature = "zip")]
use refmd_model::fuzz::{FUZZ_ZIP_MAX_ENTRIES, fuzz_zip};
use refmd_model::fuzz::{
    RpcDeserializer, fuzz_fuzzy, fuzz_rpc_postcard, fuzz_rpc_with, fuzz_theme_package, fuzz_util,
};
use refmd_model::util::{decode_bytes, decode_id, encode_bytes, encode_id};
use refmd_model::{Call, Request, Start, WorkerMessage, decode_wire, encode_wire};

struct JsonRpc;
impl RpcDeserializer for JsonRpc {
    fn decode<'a, T: serde::Deserialize<'a>>(&self, bytes: &'a [u8]) {
        let _ = serde_json::from_slice::<T>(bytes);
    }
}

fn fuzz_rpc_json(bytes: &[u8]) {
    fuzz_rpc_with(bytes, &JsonRpc);
}

fn mutate_bytes(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 5 {
        0 => out[idx] ^= 1u8 << ((op >> 3) & 7),
        1 => out.truncate(idx),
        2 => out.extend_from_slice(if extra.is_empty() { &[0x42] } else { extra }),
        3 => {
            let end = (idx + 1 + (extra.len() % 12)).min(out.len());
            out.drain(idx..end);
        }
        _ => {
            for (i, &b) in extra.iter().enumerate() {
                if idx + i < out.len() {
                    out[idx + i] = b;
                }
            }
        }
    }
    out
}

#[cfg(feature = "zip")]
#[test]
fn bva_zip_entry_cap_path_traversal_and_high_compression() {
    use refmd_model::zip::{ZipError, entries_up_to, read, write_entries};

    // 0B, 1B, and truncated EOCD.
    assert_eq!(entries_up_to(&[], 64).unwrap_err(), ZipError::Unreadable);
    assert_eq!(
        entries_up_to(&[0x50], 64).unwrap_err(),
        ZipError::Unreadable
    );

    // Exact entry cap: 64 accepted, 65 rejected.
    let names_65: Vec<String> = (0..65).map(|i| format!("file_{i:02}.md")).collect();
    let entries_64: Vec<(&str, &[u8], bool)> = names_65[..64]
        .iter()
        .map(|n| (n.as_str(), b"ok".as_slice(), false))
        .collect();
    let zip_64 = write_entries(&entries_64).unwrap();
    assert_eq!(
        entries_up_to(&zip_64, FUZZ_ZIP_MAX_ENTRIES).unwrap().len(),
        64
    );
    fuzz_zip(&zip_64);
    // Truncated-by-1 and trailing-1-byte on valid ZIP.
    fuzz_zip(&zip_64[..zip_64.len() - 1]);
    let mut trailing = zip_64.clone();
    trailing.push(0x00);
    fuzz_zip(&trailing);

    let entries_65: Vec<(&str, &[u8], bool)> = names_65
        .iter()
        .map(|n| (n.as_str(), b"ok".as_slice(), false))
        .collect();
    let zip_65 = write_entries(&entries_65).unwrap();
    assert_eq!(
        entries_up_to(&zip_65, FUZZ_ZIP_MAX_ENTRIES).unwrap_err(),
        ZipError::TooLarge
    );

    // Path traversal & absolute / backslash paths rejected.
    for bad in ["../evil.md", "a/../../evil.md", "/etc/passwd", "a\\evil.md"] {
        let z = write_entries(&[(bad, b"x", false)]).unwrap();
        assert_eq!(
            entries_up_to(&z, 64).unwrap_err(),
            ZipError::Entry(bad.into())
        );
    }

    // High-compression deflated payload (64 KiB of zeros) round-trips cleanly.
    let zeros = vec![0u8; 64 * 1024];
    let deflated_zip = write_entries(&[("zeros.bin", &zeros, true)]).unwrap();
    let parsed = entries_up_to(&deflated_zip, 64).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(read(&deflated_zip, &parsed[0]).unwrap(), zeros);
    fuzz_zip(&deflated_zip);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC1 + EC2: Valid RPC JSON/postcard envelopes round-trip & survive mutations.
    #[test]
    fn ec1_and_ec2_rpc_envelopes_round_trip_and_mutate(
        id in any::<u32>(),
        ws_id in any::<[u8; 16]>(),
        doc_id in any::<[u8; 16]>(),
        text in "(?s).{0,128}",
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let req = Request {
            id,
            call: Call::SetText {
                workspace: encode_id(&ws_id),
                resource: encode_id(&doc_id),
                text,
            },
        };
        let json_bytes = serde_json::to_vec(&req).unwrap();
        prop_assert_eq!(serde_json::from_slice::<Request>(&json_bytes).unwrap(), req.clone());
        let wire_bytes = encode_wire(&req).unwrap();
        prop_assert_eq!(decode_wire::<Request>(&wire_bytes).unwrap(), req);

        // EC2 structural mutation of valid JSON & postcard frames.
        fuzz_rpc_json(&mutate_bytes(&json_bytes, op, pos, &extra));
        fuzz_rpc_postcard(&mutate_bytes(&wire_bytes, op, pos, &extra));

        let msg = WorkerMessage::Response {
            id,
            result: Ok(refmd_model::Reply::Started {
                start: Start::Open {
                    account: encode_id(&ws_id),
                    enrolled: true,
                },
            }),
        };
        let msg_wire = encode_wire(&msg).unwrap();
        prop_assert_eq!(decode_wire::<WorkerMessage>(&msg_wire).unwrap(), msg);
        fuzz_rpc_postcard(&mutate_bytes(&msg_wire, op, pos, &extra));
    }

    // EC1 + EC2: Valid stored & deflated ZIP round-trip + structural mutation.
    #[cfg(feature = "zip")]
    #[test]
    fn ec1_and_ec2_zip_round_trip_and_mutate(
        name in "[a-zA-Z0-9_-]{1,16}(\\.[a-z]{1,4})?",
        body in prop::collection::vec(any::<u8>(), 0..256),
        deflated in any::<bool>(),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let archive = refmd_model::zip::write_entries(&[(&name, &body, deflated)]).unwrap();
        let entries = refmd_model::zip::entries_up_to(&archive, FUZZ_ZIP_MAX_ENTRIES).unwrap();
        prop_assert_eq!(entries.len(), 1);
        prop_assert_eq!(refmd_model::zip::read(&archive, &entries[0]).unwrap(), body);

        fuzz_zip(&mutate_bytes(&archive, op, pos, &extra));
    }

    // EC4: Arbitrary multi-line Unicode & adversarial bytes.
    #[test]
    fn ec4_fuzzy_theme_util_and_rpc_never_panic(
        raw_query in "(?s).{0,64}",
        text in "(?s).{0,128}",
        field2 in "(?s).{0,64}",
        positions in prop::collection::vec(0usize..160, 0..32),
        id_bytes in any::<[u8; 16]>(),
        raw_bytes in prop::collection::vec(any::<u8>(), 0..256),
    ) {
        fuzz_fuzzy(&raw_query, &text, &field2, &positions);
        fuzz_theme_package(&text, &raw_bytes, &raw_query);

        prop_assert_eq!(decode_id(&encode_id(&id_bytes)), Some(id_bytes));
        prop_assert_eq!(decode_bytes(&encode_bytes(&raw_bytes)), Some(raw_bytes.clone()));
        fuzz_util(&text, &field2);

        fuzz_rpc_json(&raw_bytes);
        fuzz_rpc_postcard(&raw_bytes);
        #[cfg(feature = "zip")]
        fuzz_zip(&raw_bytes);
    }
}
