// RefMD Micro-WASI plugin written in MoonBit (`moon build --target wasm`).

fn refmd_call(ptr : Int, len : Int) -> Int64 = "refmd" "call"

fn wasi_fd_write(fd : Int, iovs : Int, iovs_len : Int, nwritten : Int) -> Int = "wasi_snapshot_preview1" "fd_write"

extern "wasm" fn load8(pos : Int) -> Int =
  #|(func (param $p i32) (result i32) (i32.load8_u (local.get $p)))

extern "wasm" fn store8(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store8 (local.get $p) (local.get $v)))

extern "wasm" fn store32(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store (local.get $p) (local.get $v)))

// Scratch arena in [1024, 65536), safely below MoonBit's heap-start-address (65536).
let arena_head : Ref[Int] = { val: 1024 }

pub fn refmd_alloc(size : Int) -> Int {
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

pub fn refmd_dealloc(_ptr : Int, _size : Int) -> Unit {
  // Arena resets automatically between allocations.
}

fn write_ascii(text : String) -> (Int, Int) {
  let len = text.length()
  let ptr = refmd_alloc(len)
  for i = 0; i < len; i = i + 1 {
    store8(ptr + i, text.code_unit_at(i).to_int() & 0x7f)
  }
  (ptr, len)
}

fn read_ascii(ptr : Int, len : Int) -> String {
  let buf = StringBuilder::new()
  for i = 0; i < len; i = i + 1 {
    buf.write_char(Int::unsafe_to_char(load8(ptr + i)))
  }
  buf.to_string()
}

fn log_stderr(msg : String) -> Unit {
  let (ptr, len) = write_ascii(msg)
  // Place ciovec at address 512 and nwritten at 520 (below arena start 1024).
  store32(512, ptr)
  store32(516, len)
  let _ = wasi_fd_write(2, 512, 1, 520)
}

fn return_json(json_text : String) -> Int64 {
  let (ptr, len) = write_ascii(json_text)
  (ptr.to_int64() << 32) | (len.to_int64() & 0xffffffffL)
}

fn host_call(payload : String) -> Unit {
  let (ptr, len) = write_ascii(payload)
  let _ = refmd_call(ptr, len)
}

pub fn refmd_handle(ptr : Int, len : Int) -> Int64 {
  let req = read_ascii(ptr, len)
  if req.contains("\"plugin.activate\"") {
    log_stderr("MoonBit Micro-WASI plugin activated!\n")
    return return_json("{\"result\":null}")
  }
  if req.contains("\"command.run\"") {
    host_call("{\"method\":\"notify\",\"params\":{\"title\":\"MoonBit Plugin\",\"body\":\"Hello from MoonBit plugin!\"}}")
    return return_json("{\"result\":{\"ok\":true}}")
  }
  return_json("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}")
}
