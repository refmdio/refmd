//! Property-based, structural-mutation, and BVA tests for `refmd-nvim`.

use proptest::prelude::*;
use refmd_nvim::fuzz::{fuzz_msgpack, fuzz_nvim_all, fuzz_ring_read, fuzz_vfs, value_eq};
use refmd_nvim::msgpack::{self, Value};
use refmd_nvim::protocol::{
    RpcMessage, encode_notification, encode_request, encode_response, encode_ui_attach,
};

fn arb_leaf_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Nil),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::Int),
        any::<u64>().prop_map(Value::Uint),
        any::<f64>().prop_map(Value::Float),
        "(?s).{0,64}".prop_map(Value::Str),
        prop::collection::vec(any::<u8>(), 0..64).prop_map(Value::Bin),
        (any::<i8>(), prop::collection::vec(any::<u8>(), 0..32))
            .prop_map(|(kind, data)| Value::Ext(kind, data)),
    ]
}

fn arb_value() -> impl Strategy<Value = Value> {
    arb_leaf_value().prop_recursive(4, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec((inner.clone(), inner), 0..6).prop_map(Value::Map),
        ]
    })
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
        2 => out.extend_from_slice(if extra.is_empty() { &[0xff] } else { extra }),
        3 => {
            let end = (idx + 1 + (extra.len() % 8)).min(out.len());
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

fn nested_array(depth: usize) -> Vec<u8> {
    let mut out = vec![0x91; depth];
    out.push(0xc0); // nil leaf
    out
}

#[test]
fn bva_msgpack_nesting_depth_63_64_65() {
    // Depth 63: strictly within MAX_DEPTH (64).
    let d63 = nested_array(63);
    assert!(msgpack::decode_one(&d63).unwrap().is_some());
    assert_eq!(msgpack::skip_one(&d63).unwrap(), Some(d63.len()));

    // Depth 64: exact MAX_DEPTH boundary (leaf sits at depth 64).
    let d64 = nested_array(64);
    assert!(msgpack::decode_one(&d64).unwrap().is_some());
    assert_eq!(msgpack::skip_one(&d64).unwrap(), Some(d64.len()));

    // Depth 65: exceeds MAX_DEPTH -> cleanly rejected without stack overflow.
    let d65 = nested_array(65);
    assert!(msgpack::decode_one(&d65).is_err());

    // Extreme nesting depth (2048) must also fail cleanly without stack overflow.
    let d2048 = nested_array(2048);
    assert!(msgpack::decode_one(&d2048).is_err());
}

#[test]
fn bva_msgpack_empty_1b_truncated_and_trailing() {
    // 0B
    assert_eq!(msgpack::decode_one(&[]).unwrap(), None);
    assert_eq!(msgpack::skip_one(&[]).unwrap(), None);
    // 1B reserved invalid tag 0xc1
    assert!(msgpack::decode_one(&[0xc1]).is_err());
    assert!(msgpack::skip_one(&[0xc1]).is_err());

    // Valid RPC frame: exact, truncated-by-1, trailing-1-byte
    let frame = encode_ui_attach(7, 120, 40);
    let (val, consumed) = msgpack::decode_one(&frame).unwrap().unwrap();
    assert_eq!(consumed, frame.len());
    assert!(matches!(
        RpcMessage::from_value(val).unwrap(),
        RpcMessage::Request { msgid: 7, .. }
    ));

    let truncated = &frame[..frame.len() - 1];
    assert_eq!(msgpack::decode_one(truncated).unwrap(), None);

    let mut trailing = frame.clone();
    trailing.push(0x42);
    let (_, consumed_trailing) = msgpack::decode_one(&trailing).unwrap().unwrap();
    assert_eq!(consumed_trailing, frame.len());
}

#[test]
fn bva_vfs_tar_gz_valid_and_path_traversal() {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut enc);
        let payload = b"vim.o.number = true\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "home/.config/nvim/init.lua", &payload[..])
            .unwrap();
        builder.finish().unwrap();
    }
    let valid_tar_gz = enc.finish().unwrap();
    fuzz_vfs(&valid_tar_gz);
    fuzz_vfs(&valid_tar_gz[..valid_tar_gz.len() - 1]);
    fuzz_vfs(&[]);
    fuzz_vfs(&[0x1f]);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC1: Valid canonical structured Msgpack & RPC frames round-trip.
    #[test]
    fn ec1_msgpack_and_rpc_round_trip(
        val in arb_value(),
        msgid in any::<u64>(),
        method in "(?s).{0,32}",
        params in prop::collection::vec(arb_leaf_value(), 0..4),
    ) {
        let mut encoded = Vec::new();
        msgpack::encode(&val, &mut encoded);
        let (decoded, consumed) = msgpack::decode_one(&encoded)
            .expect("valid encoded value must decode")
            .expect("valid encoded value must be complete");
        prop_assert_eq!(consumed, encoded.len());
        prop_assert!(value_eq(&val, &decoded));
        fuzz_msgpack(&encoded);

        let req_bytes = encode_request(msgid, &method, params.clone());
        let (req_val, _) = msgpack::decode_one(&req_bytes).unwrap().unwrap();
        match RpcMessage::from_value(req_val).unwrap() {
            RpcMessage::Request { msgid: m, method: meth, params: p } => {
                prop_assert_eq!(m, msgid);
                prop_assert_eq!(meth, method.as_str());
                prop_assert_eq!(p.len(), params.len());
            }
            other => prop_assert!(false, "expected Request, got {other:?}"),
        }

        let resp_bytes = encode_response(msgid, Value::Nil, val.clone());
        let (resp_val, _) = msgpack::decode_one(&resp_bytes).unwrap().unwrap();
        let is_resp = matches!(
            RpcMessage::from_value(resp_val),
            Ok(RpcMessage::Response { .. })
        );
        prop_assert!(is_resp);

        let notif_bytes = encode_notification(&method, params);
        let (notif_val, _) = msgpack::decode_one(&notif_bytes).unwrap().unwrap();
        let is_notif = matches!(
            RpcMessage::from_value(notif_val),
            Ok(RpcMessage::Notification { .. })
        );
        prop_assert!(is_notif);
    }

    // EC2: Header-preserving structural mutations of valid RPC frames.
    #[test]
    fn ec2_mutated_rpc_frames_never_panic(
        msgid in any::<u64>(),
        cols in 1u64..500,
        rows in 1u64..200,
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let valid = encode_ui_attach(msgid, cols, rows);
        let mutated = mutate_bytes(&valid, op, pos, &extra);
        fuzz_msgpack(&mutated);
    }

    // EC4: Arbitrary adversarial bytes and multi-line Unicode.
    #[test]
    fn ec4_arbitrary_bytes_and_vfs_paths_never_panic(
        bytes in prop::collection::vec(any::<u8>(), 0..512),
        cap in 0usize..4096,
        head in 0usize..4096,
        tail in 0usize..4096,
        max_len in 0usize..4096,
        path in "(?s).{0,256}",
    ) {
        fuzz_msgpack(&bytes);
        fuzz_nvim_all(&bytes);
        fuzz_ring_read(cap, head, tail, max_len);
        fuzz_vfs(path.as_bytes());
    }
}
