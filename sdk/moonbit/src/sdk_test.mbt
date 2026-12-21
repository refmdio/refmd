test "json_escape escapes control characters and quotes" {
  assert_eq(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd")
}

test "json_escape preserves UTF-16 surrogate pairs (non-BMP emoji)" {
  assert_eq(json_escape("hello 🚀 world"), "hello 🚀 world")
}

test "alloc returns 0 on arena exhaustion instead of silent wrap" {
  reset_arena()
  let first = alloc(40000)
  assert_true(first >= 1024)
  assert_eq(alloc(40000), 0)
  reset_arena()
  assert_eq(alloc(16), 1024)
}

test "pack_slice and unpack_slice round-trip" {
  let packed = pack_slice(1024, 42)
  assert_eq(unpack_slice(packed), (1024, 42))
}
