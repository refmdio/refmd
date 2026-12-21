test "json_escape escapes control characters and quotes" {
  assert_eq(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd")
}

test "pack_slice and unpack_slice round-trip" {
  let packed = pack_slice(1024, 42)
  assert_eq(unpack_slice(packed), (1024, 42))
}
