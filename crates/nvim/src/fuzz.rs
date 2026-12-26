//! Single-source fuzz harnesses and invariant oracles for `refmd-nvim`.

use crate::msgpack::{self, Value};
use crate::plan_ring_read;
use crate::protocol::RpcMessage;

/// Maximum entries and uncompressed tar bytes allowed during fuzzing of `Vfs`
/// so adversarial gzip bombs are rejected directly by `Vfs::unpack_tar_gz_bounded`.
#[cfg(any(test, feature = "vfs"))]
const MAX_FUZZ_TAR_ENTRIES: usize = 64;
#[cfg(any(test, feature = "vfs"))]
const MAX_FUZZ_TAR_UNCOMPRESSED: usize = 256 * 1024;

/// Compares two MessagePack values for structural equality, treating `NaN == NaN`
/// so float round-trip assertions hold on arbitrary IEEE-754 bit patterns.
pub fn value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Uint(x), Value::Uint(y)) => x == y,
        (Value::Int(x), Value::Uint(y)) | (Value::Uint(y), Value::Int(x)) => {
            *x >= 0 && (*x as u64) == *y
        }
        (Value::Float(x), Value::Float(y)) => (x.is_nan() && y.is_nan()) || x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Bin(x), Value::Bin(y)) => x == y,
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| value_eq(x, y))
        }
        (Value::Map(xs), Value::Map(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|((kx, vx), (ky, vy))| value_eq(kx, ky) && value_eq(vx, vy))
        }
        (Value::Ext(tx, bx), Value::Ext(ty, by)) => tx == ty && bx == by,
        _ => false,
    }
}

/// Fuzzes MessagePack `skip_one`, `decode_one`, `decode_nvim_rpc_one`,
/// encode/decode round-trip, and `RpcMessage::from_value`.
pub fn fuzz_msgpack(data: &[u8]) {
    let skip_res = msgpack::skip_one(data);
    let decode_res = msgpack::decode_one(data);

    if let Ok(Some((val, consumed))) = decode_res {
        assert!(consumed <= data.len(), "consumed exceeds input length");
        if let Ok(Some(skipped)) = skip_res {
            assert_eq!(
                skipped, consumed,
                "skip_one and decode_one disagreed on frame length"
            );
        }

        let mut reencoded = Vec::new();
        msgpack::encode(&val, &mut reencoded);
        let (roundtripped, re_consumed) = msgpack::decode_one(&reencoded)
            .expect("re-encoded msgpack must decode cleanly")
            .expect("re-encoded msgpack must be complete");
        assert_eq!(re_consumed, reencoded.len());
        assert!(
            value_eq(&val, &roundtripped),
            "msgpack round-trip mismatch: {val:?} != {roundtripped:?}"
        );

        let _ = RpcMessage::from_value(val);
    }

    if let Ok(Some((maybe_val, consumed))) = msgpack::decode_nvim_rpc_one(data) {
        assert!(consumed <= data.len());
        if let Some(val) = maybe_val {
            let _ = RpcMessage::from_value(val);
        }
    }
}

/// Fuzzes `plan_ring_read` geometry and verifies circular-buffer invariants.
pub fn fuzz_ring_read(cap: usize, head: usize, tail: usize, max_len: usize) {
    if let Some(plan) = plan_ring_read(cap, head, tail, max_len) {
        assert!(cap > 0);
        assert!(plan.total() > 0);
        assert!(plan.total() <= max_len);
        assert!(plan.total() < cap);
        assert_eq!(plan.first_start, head);
        assert!(plan.first_start + plan.first_len <= cap);
        assert!(plan.second_len <= tail);
        assert!(plan.new_head < cap);
    }
}

/// Fuzzes VFS path normalization and bounded `tar.gz` unpacking.
#[cfg(any(test, feature = "vfs"))]
pub fn fuzz_vfs(data: &[u8]) {
    use crate::vfs::{Vfs, join_path, normalize};

    if let Ok(text) = std::str::from_utf8(data) {
        let norm = normalize(text);
        assert!(!norm.starts_with('/'));
        assert!(!norm.ends_with('/'));
        assert!(!norm.split('/').any(|s| s == ".." || s == "."));

        let (base, rel) = text.split_once('\0').unwrap_or(("home/.config", text));
        let joined = join_path(base, rel);
        assert!(!joined.starts_with('/'));
        assert!(!joined.split('/').any(|s| s == ".." || s == "."));
    }

    let mut vfs = Vfs::new();
    let _ = vfs.unpack_tar_gz_bounded(data, MAX_FUZZ_TAR_ENTRIES, MAX_FUZZ_TAR_UNCOMPRESSED);
}

/// Unified libFuzzer entrypoint for `nvim_msgpack`.
pub fn fuzz_nvim_all(data: &[u8]) {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };
    match mode % 3 {
        0 => fuzz_msgpack(payload),
        1 => {
            if payload.len() >= 8 {
                let cap = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let head = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let tail = u16::from_le_bytes([payload[4], payload[5]]) as usize;
                let max_len = u16::from_le_bytes([payload[6], payload[7]]) as usize;
                fuzz_ring_read(cap, head, tail, max_len);
            }
        }
        _ => {
            #[cfg(any(test, feature = "vfs"))]
            fuzz_vfs(payload);
            #[cfg(not(any(test, feature = "vfs")))]
            fuzz_msgpack(payload);
        }
    }
}
