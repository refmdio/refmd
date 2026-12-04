//! Loading of vector files.

use serde_json::Value;

/// Parses a vector file under `tests/vectors`.
pub(super) fn load(path: &str) -> Value {
    let full = format!("{}/tests/vectors/{path}", env!("CARGO_MANIFEST_DIR"));
    let text =
        std::fs::read_to_string(&full).unwrap_or_else(|error| panic!("reading {full}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parsing {full}: {error}"))
}

/// Reads a vector file under `tests/vectors` as text.
pub(super) fn text(path: &str) -> String {
    let full = format!("{}/tests/vectors/{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&full).unwrap_or_else(|error| panic!("reading {full}: {error}"))
}

/// Decodes hexadecimal, accepting upper and lower case.
pub(super) fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex length");
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex digit"))
        .collect()
}

/// The hex field `name` of `value`, or empty bytes if it is absent.
pub(super) fn bytes(value: &Value, name: &str) -> Vec<u8> {
    value
        .get(name)
        .and_then(Value::as_str)
        .map(hex)
        .unwrap_or_default()
}

/// The string field `name` of `value`.
pub(super) fn string<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name]
        .as_str()
        .unwrap_or_else(|| panic!("missing field {name}"))
}

/// The tests of every group of a vector file whose group satisfies `select`.
pub(super) fn tests(file: &Value, select: impl Fn(&Value) -> bool) -> Vec<(&Value, &Value)> {
    let mut selected = Vec::new();
    for group in file["testGroups"].as_array().expect("test groups") {
        if select(group) {
            for test in group["tests"].as_array().expect("tests") {
                selected.push((group, test));
            }
        }
    }
    assert!(!selected.is_empty(), "no tests selected");
    selected
}

/// Converts a slice to a fixed-size array.
pub(super) fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes.try_into().expect("length")
}

/// Asserts that `actual` equals `expected`, reporting only lengths and the
/// first differing offset instead of the bytes.
#[track_caller]
pub(super) fn assert_bytes(actual: &[u8], expected: &[u8], context: impl core::fmt::Display) {
    if actual != expected {
        let first = actual
            .iter()
            .zip(expected)
            .position(|(left, right)| left != right)
            .unwrap_or(actual.len().min(expected.len()));
        panic!(
            "{context}: {} bytes differ from the expected {} bytes at offset {first}",
            actual.len(),
            expected.len()
        );
    }
}
