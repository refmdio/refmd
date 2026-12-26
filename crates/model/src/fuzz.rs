//! Single-source fuzz harnesses and invariant oracles for `refmd-model`.

use crate::decode_wire;
use crate::dto::{Start, Status};
use crate::fuzzy::{Query, fuzzy_match, highlight_ranges};
use crate::rpc::{
    BusMessage, Call, IncomingBusMessage, PresenceSender, Reply, Request, TabMessage, WorkerMessage,
};
use crate::theme_package::{classify_theme_entry, is_theme_font_signature, is_valid_theme_id};
use crate::util::{
    decode_bytes, decode_id, is_federated_handle, is_password_protected_share_url,
    is_valid_handle_localpart, is_valid_handle_localpart_input, is_valid_server_name,
    sanitize_export_name, sanitize_file_name, splice,
};

/// Maximum ZIP entry count enforced during fuzzing.
#[cfg(feature = "zip")]
pub const FUZZ_ZIP_MAX_ENTRIES: usize = 64;

/// Maximum single ZIP entry uncompressed size read during fuzzing (1 MiB).
#[cfg(feature = "zip")]
const FUZZ_ZIP_MAX_ENTRY_BYTES: u64 = 1 << 20;

/// Fuzzes fuzzy search query parsing, matching, and highlight range invariants.
pub fn fuzz_fuzzy(raw_query: &str, text: &str, field2: &str, positions: &[usize]) {
    let q = Query::parse(raw_query);
    let qi = Query::parse_case_insensitive(raw_query);
    for query in [&q, &qi] {
        if let Some(m) = query.match_text(text) {
            for r in highlight_ranges(text, &m.positions) {
                assert!(r.start <= r.end && r.end <= text.len());
                assert!(text.is_char_boundary(r.start));
                assert!(text.is_char_boundary(r.end));
            }
        }
        let _ = query.match_fields(&[(text, 10), (field2, 5)]);
    }
    let _ = fuzzy_match(raw_query, text);
    for r in highlight_ranges(text, positions) {
        assert!(r.start <= r.end && r.end <= text.len());
        assert!(text.is_char_boundary(r.start));
        assert!(text.is_char_boundary(r.end));
    }
}

/// Fuzzes fuzzy search from a single NUL-delimited text buffer (for libFuzzer).
pub fn fuzz_fuzzy_text(text: &str) {
    let (query_text, haystack) = text.split_once('\0').unwrap_or((text, text));
    fuzz_fuzzy(query_text, haystack, query_text, &[]);
}

/// Fuzzes theme package classifiers and font signature checks.
pub fn fuzz_theme_package(path: &str, data: &[u8], id: &str) {
    let _ = classify_theme_entry(path);
    let _ = is_theme_font_signature(data);
    let _ = is_valid_theme_id(id);
}

/// Fuzzes `util` codecs, filename sanitizers, validators, and `splice`
/// reconstruction invariants.
pub fn fuzz_util(a: &str, b: &str) {
    let _ = decode_id(a);
    let _ = decode_bytes(a);

    let exp = sanitize_export_name(a);
    assert!(!exp.is_empty());
    let file = sanitize_file_name(a, "Untitled");
    assert!(!file.is_empty());

    if let Some((start, delete_len, insert)) = splice(a, b) {
        assert!(start <= a.len());
        assert!(start + delete_len <= a.len());
        assert!(a.is_char_boundary(start));
        assert!(a.is_char_boundary(start + delete_len));
        let mut reconstructed = String::new();
        reconstructed.push_str(&a[..start]);
        reconstructed.push_str(insert);
        reconstructed.push_str(&a[start + delete_len..]);
        assert_eq!(reconstructed, b);
    } else {
        assert_eq!(a, b);
    }

    let _ = is_password_protected_share_url(a);
    let _ = is_valid_server_name(a.as_bytes());
    let _ = is_valid_handle_localpart(a);
    let _ = is_valid_handle_localpart_input(a);
    let _ = is_federated_handle(a);
}

/// Single-buffer adapter for `util` and `theme_package` fuzzing.
pub fn fuzz_util_and_theme(payload: &[u8]) {
    let _ = is_valid_server_name(payload);
    let _ = is_theme_font_signature(payload);
    if let Ok(text) = std::str::from_utf8(payload) {
        let _ = classify_theme_entry(text);
        let _ = is_valid_theme_id(text);
        let (old, new) = text.split_once('\0').unwrap_or((text, ""));
        fuzz_util(old, new);
    }
}

pub use serde::Deserialize;

/// Deserializer adapter allowing callers (e.g. `serde_json` in tests and
/// `test/fuzz`) to sweep every RPC wire envelope without pulling `serde_json`
/// into `refmd-model`'s non-dev dependencies.
pub trait RpcDeserializer {
    fn decode<'a, T: Deserialize<'a>>(&self, bytes: &'a [u8]);
}

/// Sweeps every Web Worker / RPC wire envelope type with `deserializer`.
pub fn fuzz_rpc_with<D: RpcDeserializer>(bytes: &[u8], deserializer: &D) {
    deserializer.decode::<Request>(bytes);
    deserializer.decode::<Call>(bytes);
    deserializer.decode::<WorkerMessage>(bytes);
    deserializer.decode::<Reply>(bytes);
    deserializer.decode::<PresenceSender>(bytes);
    deserializer.decode::<BusMessage>(bytes);
    deserializer.decode::<IncomingBusMessage>(bytes);
    deserializer.decode::<TabMessage>(bytes);
    deserializer.decode::<Start>(bytes);
    deserializer.decode::<Status>(bytes);
}

/// Fuzzes `postcard` binary deserialization of all Web Worker / RPC envelopes.
pub fn fuzz_rpc_postcard(bytes: &[u8]) {
    struct Postcard;
    impl RpcDeserializer for Postcard {
        fn decode<'a, T: serde::Deserialize<'a>>(&self, bytes: &'a [u8]) {
            let _ = decode_wire::<T>(bytes);
        }
    }
    fuzz_rpc_with(bytes, &Postcard);
}

/// Fuzzes `refmd_model::zip` parsing & decompression and enforces entry-count
/// caps and path-traversal rejection invariants.
#[cfg(feature = "zip")]
pub fn fuzz_zip(bytes: &[u8]) {
    use crate::zip;

    let _ = zip::parse_central_directory(bytes, FUZZ_ZIP_MAX_ENTRIES);
    if let Ok(entries) = zip::entries_up_to(bytes, FUZZ_ZIP_MAX_ENTRIES) {
        assert!(entries.len() <= FUZZ_ZIP_MAX_ENTRIES);
        for entry in &entries {
            assert!(
                !zip::is_unsafe_path(&entry.name),
                "zip::entries_up_to accepted unsafe path: {}",
                entry.name
            );
            if entry.size <= FUZZ_ZIP_MAX_ENTRY_BYTES
                && let Ok(content) = zip::read(bytes, entry)
            {
                assert_eq!(content.len() as u64, entry.size);
            }
        }
    }
}
