// RefMD Micro-WASI plugin written in MoonBit (`moon build --target wasm`).

///|
fn refmd_call(ptr : Int32, len : Int32) -> Int64 = "refmd" "call"

///|
fn wasi_fd_write(
  fd : Int32,
  iovs : Int32,
  iovs_len : Int32,
  nwritten : Int32,
) -> Int32 = "wasi_snapshot_preview1" "fd_write"

///|
extern "wasm" fn load8(pos : Int32) -> Int32 =
  #|(func (param $p i32) (result i32) (i32.load8_u (local.get $p)))

///|
extern "wasm" fn store8(pos : Int32, val : Int32) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store8 (local.get $p) (local.get $v)))

///|
extern "wasm" fn store32(pos : Int32, val : Int32) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store (local.get $p) (local.get $v)))

// Scratch arena in [1024, 65000), safely below MoonBit's heap-start-address (65536).

///|
let arena_head : Ref[Int32] = { val: 1024, }

///|
pub fn refmd_alloc(size : Int32) -> Int32 {
  let aligned = (size + 7) & -8
  if size <= 0 || arena_head.val + aligned > 65000 {
    return 0
  }
  let ptr = arena_head.val
  arena_head.val = ptr + aligned
  ptr
}

///|
pub fn refmd_dealloc(_ptr : Int32, _size : Int32) -> Unit {

}

///|
fn write_utf8(text : String) -> (Int32, Int32) {
  let n = text.length()
  let mut byte_len = 0
  let mut i = 0
  while i < n {
    let cu = text.code_unit_at(i).to_int()
    if cu >= 0xd800 && cu <= 0xdbff && i + 1 < n {
      let lo = text.code_unit_at(i + 1).to_int()
      if lo >= 0xdc00 && lo <= 0xdfff {
        byte_len = byte_len + 4
        i = i + 2
        continue
      }
    }
    if cu < 0x80 {
      byte_len = byte_len + 1
    } else if cu < 0x800 {
      byte_len = byte_len + 2
    } else {
      byte_len = byte_len + 3
    }
    i = i + 1
  }
  let ptr = refmd_alloc(byte_len)
  if ptr == 0 {
    return (0, 0)
  }
  let mut pos = ptr
  let mut j = 0
  while j < n {
    let cu = text.code_unit_at(j).to_int()
    if cu >= 0xd800 && cu <= 0xdbff && j + 1 < n {
      let lo = text.code_unit_at(j + 1).to_int()
      if lo >= 0xdc00 && lo <= 0xdfff {
        let cp = 0x10000 + ((cu - 0xd800) << 10) + (lo - 0xdc00)
        store8(pos, 0xf0 | ((cp >> 18) & 0x07))
        store8(pos + 1, 0x80 | ((cp >> 12) & 0x3f))
        store8(pos + 2, 0x80 | ((cp >> 6) & 0x3f))
        store8(pos + 3, 0x80 | (cp & 0x3f))
        pos = pos + 4
        j = j + 2
        continue
      }
    }
    if cu < 0x80 {
      store8(pos, cu)
      pos = pos + 1
    } else if cu < 0x800 {
      store8(pos, 0xc0 | ((cu >> 6) & 0x1f))
      store8(pos + 1, 0x80 | (cu & 0x3f))
      pos = pos + 2
    } else {
      store8(pos, 0xe0 | ((cu >> 12) & 0x0f))
      store8(pos + 1, 0x80 | ((cu >> 6) & 0x3f))
      store8(pos + 2, 0x80 | (cu & 0x3f))
      pos = pos + 3
    }
    j = j + 1
  }
  (ptr, byte_len)
}

///|
fn read_utf8(ptr : Int32, len : Int32) -> String {
  let buf = StringBuilder()
  let mut i = 0
  while i < len {
    let b0 = load8(ptr + i)
    if b0 < 0x80 {
      buf.write_char(Int32::unsafe_to_char(b0))
      i = i + 1
    } else if (b0 & 0xe0) == 0xc0 && i + 1 < len {
      let b1 = load8(ptr + i + 1)
      let cp = ((b0 & 0x1f) << 6) | (b1 & 0x3f)
      buf.write_char(Int32::unsafe_to_char(cp))
      i = i + 2
    } else if (b0 & 0xf0) == 0xe0 && i + 2 < len {
      let b1 = load8(ptr + i + 1)
      let b2 = load8(ptr + i + 2)
      let cp = ((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f)
      buf.write_char(Int32::unsafe_to_char(cp))
      i = i + 3
    } else if (b0 & 0xf8) == 0xf0 && i + 3 < len {
      let b1 = load8(ptr + i + 1)
      let b2 = load8(ptr + i + 2)
      let b3 = load8(ptr + i + 3)
      let cp = ((b0 & 0x07) << 18) |
        ((b1 & 0x3f) << 12) |
        ((b2 & 0x3f) << 6) |
        (b3 & 0x3f)
      buf.write_char(Int32::unsafe_to_char(cp))
      i = i + 4
    } else {
      buf.write_char('\u{FFFD}')
      i = i + 1
    }
  }
  buf.to_string()
}

///|
fn log_stderr(msg : String) -> Unit {
  let (ptr, len) = write_utf8(msg)
  // Place ciovec at address 512 and nwritten at 520 (below arena start 1024).
  store32(512, ptr)
  store32(516, len)
  let _ = wasi_fd_write(2, 512, 1, 520)
}

///|
fn return_json(json_text : String) -> Int64 {
  let (ptr, len) = write_utf8(json_text)
  (ptr.to_int64() << 32) | (len.to_int64() & 0xffffffffL)
}

///|
fn host_call(payload : String) -> Unit {
  let (ptr, len) = write_utf8(payload)
  let _ = refmd_call(ptr, len)
}

///|
pub fn refmd_handle(ptr : Int32, len : Int32) -> Int64 {
  let req = read_utf8(ptr, len)
  arena_head.val = 1024
  if req.contains("\"plugin.activate\"") {
    log_stderr("MoonBit Micro-WASI plugin activated!\n")
    return return_json("{\"result\":null}")
  }
  if req.contains("\"command.run\"") {
    host_call(
      "{\"method\":\"notify\",\"params\":{\"title\":\"MoonBit Plugin\",\"body\":\"Hello from MoonBit plugin!\"}}",
    )
    return return_json("{\"result\":{\"ok\":true}}")
  }
  return_json(
    "{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}",
  )
}
