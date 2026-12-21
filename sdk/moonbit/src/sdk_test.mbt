///|
test "json_escape escapes control characters and quotes" {
  assert_eq(@sdk.json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd")
}

///|
test "json_escape preserves UTF-16 surrogate pairs (non-BMP emoji)" {
  assert_eq(@sdk.json_escape("hello 🚀 world"), "hello 🚀 world")
}

///|
test "alloc returns 0 on arena exhaustion instead of silent wrap" {
  @sdk.reset_arena()
  let first = @sdk.alloc(40000)
  assert_true(first >= 1024)
  assert_eq(@sdk.alloc(40000), 0)
  @sdk.reset_arena()
  assert_eq(@sdk.alloc(16), 1024)
}

///|
test "pack_slice and unpack_slice round-trip" {
  let packed = @sdk.pack_slice(1024, 42)
  assert_eq(@sdk.unpack_slice(packed), (1024, 42))
}
