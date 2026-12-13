// RefMD Micro-WASI Plugin SDK for MoonBit (`moon build --target wasm`).
//
// Configure your plugin's `moon.pkg.json` with:
//   "link": { "wasm": { "export-memory-name": "memory",
//     "exports": ["refmd_alloc", "refmd_dealloc", "refmd_handle"],
//     "heap-start-address": 65536 } }

fn refmd_host_call(ptr : Int, len : Int) -> Int64 = "refmd" "call"

fn wasi_fd_write(
  fd : Int,
  iovs : Int,
  iovs_len : Int,
  nwritten : Int,
) -> Int = "wasi_snapshot_preview1" "fd_write"

extern "wasm" fn load8(pos : Int) -> Int =
  #|(func (param $p i32) (result i32) (i32.load8_u (local.get $p)))

extern "wasm" fn store8(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store8 (local.get $p) (local.get $v)))

extern "wasm" fn store32(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store (local.get $p) (local.get $v)))

// Scratch arena in [1024, 65000), safely below MoonBit's heap-start-address (65536).
let arena_head : Ref[Int] = { val: 1024 }

/// Allocate `size` bytes from the linear-memory scratch arena for host FFI.
pub fn alloc(size : Int) -> Int {
  if size <= 0 {
    return 0
  }
  if arena_head.val + size > 65000 {
    arena_head.val = 1024
  }
  let ptr = arena_head.val
  arena_head.val = ptr + ((size + 7) & -8)
  ptr
}

/// Release a host-allocated buffer (arena resets automatically across requests).
pub fn dealloc(_ptr : Int, _size : Int) -> Unit {
}

/// Copy an ASCII/UTF-8-compatible string into linear memory and return `(ptr, len)`.
pub fn write_ascii(text : String) -> (Int, Int) {
  let len = text.length()
  let ptr = alloc(len)
  for i = 0; i < len; i = i + 1 {
    store8(ptr + i, text.code_unit_at(i).to_int() & 0x7f)
  }
  (ptr, len)
}

/// Read `len` bytes from linear memory at `ptr` into a MoonBit `String`.
pub fn read_ascii(ptr : Int, len : Int) -> String {
  let buf = StringBuilder::new()
  for i = 0; i < len; i = i + 1 {
    buf.write_char(Int::unsafe_to_char(load8(ptr + i)))
  }
  buf.to_string()
}

/// Pack `(ptr, len)` into the RefMD `(ptr << 32) | len` return value.
pub fn pack_slice(ptr : Int, len : Int) -> Int64 {
  (ptr.to_int64() << 32) | (len.to_int64() & 0xffffffffL)
}

/// Unpack a `(ptr << 32) | len` return value into `(ptr, len)`.
pub fn unpack_slice(packed : Int64) -> (Int, Int) {
  let ptr = ((packed >> 32) & 0xffffffffL).to_int()
  let len = (packed & 0xffffffffL).to_int()
  (ptr, len)
}

/// Return a raw JSON response string as a packed `(ptr << 32) | len` handle.
pub fn return_json(json_text : String) -> Int64 {
  let (ptr, len) = write_ascii(json_text)
  pack_slice(ptr, len)
}

/// Return a JSON-RPC success envelope `{"result":<result_json>}`.
pub fn return_ok(result_json : String) -> Int64 {
  return_json("{\"result\":" + result_json + "}")
}

/// Return a JSON-RPC error envelope `{"error":{"code":"...","message":"..."}}`.
pub fn return_error(code : String, message : String) -> Int64 {
  return_json(
    "{\"error\":{\"code\":\"" + code + "\",\"message\":\"" + message + "\"}}",
  )
}

/// Write a diagnostic line to WASI `stderr` (fd 2), streamed to RefMD's plugin log viewer.
pub fn log_stderr(msg : String) -> Unit {
  let (ptr, len) = write_ascii(msg)
  // Place ciovec at address 512 and nwritten at 520 (below arena start 1024).
  store32(512, ptr)
  store32(516, len)
  let _ = wasi_fd_write(2, 512, 1, 520)
}

/// Invoke a RefMD host capability (`refmd::call`) with a JSON request and read the JSON response.
pub fn host_call(payload : String) -> String {
  let (ptr, len) = write_ascii(payload)
  let resp = refmd_host_call(ptr, len)
  let (rptr, rlen) = unpack_slice(resp)
  if rptr == 0 || rlen <= 0 {
    return ""
  }
  read_ascii(rptr, rlen)
}

/// Show a toast notification in RefMD via `notify`.
pub fn host_notify(title : String, body : String) -> String {
  host_call(
    "{\"method\":\"notify\",\"params\":{\"title\":\"" + title + "\",\"body\":\"" + body + "\"}}",
  )
}
