// RefMD Micro-WASI Plugin SDK for MoonBit (`moon build --target wasm`).
//
// Configure your plugin's `moon.pkg.json` with:
//   "link": { "wasm": { "export-memory-name": "memory",
//     "exports": ["refmd_alloc", "refmd_dealloc", "refmd_handle"],
//     "heap-start-address": 65536 } }

///|
fn refmd_host_call(ptr : Int32, len : Int32) -> Int64 = "refmd" "call"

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
let arena_start : Int32 = 1024

///|
let arena_end : Int32 = 65000

///|
let arena_head : Ref[Int32] = { val: 1024, }

///|
/// Reset the linear-memory scratch arena at the start of a fresh host request.
pub fn reset_arena() -> Unit {
  arena_head.val = arena_start
}

///|
/// Allocate `size` bytes from the linear-memory scratch arena for host FFI.
/// Returns `0` if `size <= 0` or the scratch arena does not have enough
/// remaining space (call `reset_arena` at each request boundary).
pub fn alloc(size : Int32) -> Int32 {
  let aligned = (size + 7) & -8
  if size <= 0 || arena_head.val + aligned > arena_end {
    return 0
  }
  let ptr = arena_head.val
  arena_head.val = ptr + aligned
  ptr
}

///|
/// Release a host-allocated buffer (call `reset_arena` at request boundaries).
pub fn dealloc(_ptr : Int32, _size : Int32) -> Unit {

}

///|
/// Encode a MoonBit UTF-16 `String` into UTF-8 bytes in linear memory and return `(ptr, len)`.
pub fn write_utf8(text : String) -> (Int32, Int32) {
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
  let ptr = alloc(byte_len)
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
/// Backward-compatible alias for [`write_utf8`].
pub fn write_ascii(text : String) -> (Int32, Int32) {
  write_utf8(text)
}

///|
/// Decode `len` UTF-8 bytes from linear memory at `ptr` into a MoonBit `String`.
pub fn read_utf8(ptr : Int32, len : Int32) -> String {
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
/// Backward-compatible alias for [`read_utf8`].
pub fn read_ascii(ptr : Int32, len : Int32) -> String {
  read_utf8(ptr, len)
}

///|
fn hex_digit(n : Int32) -> Char {
  let v = n & 0x0f
  if v < 10 {
    Int32::unsafe_to_char(48 + v)
  } else {
    Int32::unsafe_to_char(87 + v)
  }
}

///|
/// Escape `text` as a JSON string literal body (without surrounding quotes).
pub fn json_escape(text : String) -> String {
  let buf = StringBuilder()
  let n = text.length()
  let mut i = 0
  while i < n {
    let cu = text.code_unit_at(i).to_int()
    if cu == 34 {
      buf.write_string("\\\"")
    } else if cu == 92 {
      buf.write_string("\\\\")
    } else if cu == 8 {
      buf.write_string("\\b")
    } else if cu == 12 {
      buf.write_string("\\f")
    } else if cu == 10 {
      buf.write_string("\\n")
    } else if cu == 13 {
      buf.write_string("\\r")
    } else if cu == 9 {
      buf.write_string("\\t")
    } else if cu < 0x20 {
      buf.write_string("\\u00")
      buf.write_char(hex_digit(cu >> 4))
      buf.write_char(hex_digit(cu))
    } else if cu >= 0xd800 && cu <= 0xdbff && i + 1 < n {
      let lo = text.code_unit_at(i + 1).to_int()
      if lo >= 0xdc00 && lo <= 0xdfff {
        let cp = 0x10000 + ((cu - 0xd800) << 10) + (lo - 0xdc00)
        buf.write_char(Int32::unsafe_to_char(cp))
        i = i + 2
        continue
      } else {
        buf.write_string("\\u")
        buf.write_char(hex_digit(cu >> 12))
        buf.write_char(hex_digit(cu >> 8))
        buf.write_char(hex_digit(cu >> 4))
        buf.write_char(hex_digit(cu))
      }
    } else if cu >= 0xd800 && cu <= 0xdfff {
      buf.write_string("\\u")
      buf.write_char(hex_digit(cu >> 12))
      buf.write_char(hex_digit(cu >> 8))
      buf.write_char(hex_digit(cu >> 4))
      buf.write_char(hex_digit(cu))
    } else {
      buf.write_char(Int32::unsafe_to_char(cu))
    }
    i = i + 1
  }
  buf.to_string()
}

///|
/// Pack `(ptr, len)` into the RefMD `(ptr << 32) | len` return value.
pub fn pack_slice(ptr : Int32, len : Int32) -> Int64 {
  (ptr.to_int64() << 32) | (len.to_int64() & 0xffffffffL)
}

///|
/// Unpack a `(ptr << 32) | len` return value into `(ptr, len)`.
pub fn unpack_slice(packed : Int64) -> (Int32, Int32) {
  let ptr = ((packed >> 32) & 0xffffffffL).to_int()
  let len = (packed & 0xffffffffL).to_int()
  (ptr, len)
}

///|
/// Return a raw JSON response string as a packed `(ptr << 32) | len` handle.
pub fn return_json(json_text : String) -> Int64 {
  let (ptr, len) = write_utf8(json_text)
  pack_slice(ptr, len)
}

///|
/// Return a JSON-RPC success envelope `{"result":<result_json>}`.
pub fn return_ok(result_json : String) -> Int64 {
  return_json("{\"result\":" + result_json + "}")
}

///|
/// Return a JSON-RPC error envelope `{"error":{"code":"...","message":"..."}}`.
pub fn return_error(code : String, message : String) -> Int64 {
  return_json(
    "{\"error\":{\"code\":\"" +
    json_escape(code) +
    "\",\"message\":\"" +
    json_escape(message) +
    "\"}}",
  )
}

///|
/// Write a diagnostic line to WASI `stderr` (fd 2), streamed to RefMD's plugin log viewer.
pub fn log_stderr(msg : String) -> Unit {
  let (ptr, len) = write_utf8(msg)
  if ptr == 0 {
    return
  }
  // Place ciovec at address 512 and nwritten at 520 (below arena start 1024).
  store32(512, ptr)
  store32(516, len)
  let _ = wasi_fd_write(2, 512, 1, 520)
}

///|
/// Invoke a RefMD host capability (`refmd::call`) with a JSON request and read the JSON response.
pub fn host_call(payload : String) -> String {
  let (ptr, len) = write_utf8(payload)
  if ptr == 0 {
    return ""
  }
  let resp = refmd_host_call(ptr, len)
  let (rptr, rlen) = unpack_slice(resp)
  if rptr == 0 || rlen <= 0 {
    return ""
  }
  read_utf8(rptr, rlen)
}

///|
/// Build `{"method":"<method>","params":<params_json>}` and invoke `host_call`.
pub fn call_method(method_name : String, params_json : String) -> String {
  host_call(
    "{\"method\":\"" +
    json_escape(method_name) +
    "\",\"params\":" +
    params_json +
    "}",
  )
}

///|
/// Show a toast notification in RefMD via `notify`.
pub fn host_notify(title : String, body : String) -> String {
  call_method(
    "notify",
    "{\"title\":\"" +
    json_escape(title) +
    "\",\"body\":\"" +
    json_escape(body) +
    "\"}",
  )
}

// Time

///|
pub fn time_now() -> String {
  call_method("time.now", "{}")
}

///|
pub fn time_offset() -> String {
  call_method("time.offset", "{}")
}

// Documents

///|
pub fn documents_list(params_json : String) -> String {
  call_method("documents.list", params_json)
}

///|
pub fn documents_query(params_json : String) -> String {
  call_method("documents.query", params_json)
}

///|
pub fn document_get(document : String) -> String {
  call_method(
    "document.get",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn document_create(params_json : String) -> String {
  call_method("document.create", params_json)
}

///|
pub fn document_edit(params_json : String) -> String {
  call_method("document.edit", params_json)
}

///|
pub fn document_rename(document : String, title : String) -> String {
  call_method(
    "document.rename",
    "{\"document\":\"" +
    json_escape(document) +
    "\",\"title\":\"" +
    json_escape(title) +
    "\"}",
  )
}

///|
pub fn document_move(params_json : String) -> String {
  call_method("document.move", params_json)
}

///|
pub fn document_delete(document : String) -> String {
  call_method(
    "document.delete",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn search(params_json : String) -> String {
  call_method("search", params_json)
}

///|
pub fn links_outgoing(document : String) -> String {
  call_method(
    "links.outgoing",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn links_backlinks(document : String) -> String {
  call_method(
    "links.backlinks",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn history_list(params_json : String) -> String {
  call_method("history.list", params_json)
}

///|
pub fn history_get(document : String, version : String) -> String {
  call_method(
    "history.get",
    "{\"document\":\"" +
    json_escape(document) +
    "\",\"version\":\"" +
    json_escape(version) +
    "\"}",
  )
}

// Comments

///|
pub fn comments_list(document : String) -> String {
  call_method(
    "comments.list",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn comments_create(params_json : String) -> String {
  call_method("comments.create", params_json)
}

///|
pub fn comments_resolve(params_json : String) -> String {
  call_method("comments.resolve", params_json)
}

// Folders

///|
pub fn folders_list(params_json : String) -> String {
  call_method("folders.list", params_json)
}

///|
pub fn folder_create(params_json : String) -> String {
  call_method("folder.create", params_json)
}

///|
pub fn folder_rename(folder : String, title : String) -> String {
  call_method(
    "folder.rename",
    "{\"folder\":\"" +
    json_escape(folder) +
    "\",\"title\":\"" +
    json_escape(title) +
    "\"}",
  )
}

///|
pub fn folder_move(params_json : String) -> String {
  call_method("folder.move", params_json)
}

///|
pub fn folder_delete(folder : String) -> String {
  call_method("folder.delete", "{\"folder\":\"" + json_escape(folder) + "\"}")
}

// Attachments

///|
pub fn attachments_list(document : String) -> String {
  call_method(
    "attachments.list",
    "{\"document\":\"" + json_escape(document) + "\"}",
  )
}

///|
pub fn attachment_get(attachment : String) -> String {
  call_method(
    "attachment.get",
    "{\"attachment\":\"" + json_escape(attachment) + "\"}",
  )
}

///|
pub fn attachment_create(params_json : String) -> String {
  call_method("attachment.create", params_json)
}

///|
pub fn attachment_delete(attachment : String) -> String {
  call_method(
    "attachment.delete",
    "{\"attachment\":\"" + json_escape(attachment) + "\"}",
  )
}

// Data & Credentials

///|
pub fn data_get(params_json : String) -> String {
  call_method("data.get", params_json)
}

///|
pub fn data_set(params_json : String) -> String {
  call_method("data.set", params_json)
}

///|
pub fn data_patch(params_json : String) -> String {
  call_method("data.patch", params_json)
}

///|
pub fn credential_get(name : String) -> String {
  call_method("credentials.get", "{\"name\":\"" + json_escape(name) + "\"}")
}

///|
pub fn credential_set(params_json : String) -> String {
  call_method("credentials.set", params_json)
}

// Network

///|
pub fn network_fetch(params_json : String) -> String {
  call_method("network.fetch", params_json)
}

///|
pub fn network_stream(params_json : String) -> String {
  call_method("network.stream", params_json)
}

///|
pub fn network_cancel(stream : String) -> String {
  call_method(
    "network.cancel",
    "{\"stream\":\"" + json_escape(stream) + "\"}",
  )
}

// Settings

///|
pub fn settings_get() -> String {
  call_method("settings.get", "{}")
}

///|
pub fn settings_set(params_json : String) -> String {
  call_method("settings.set", params_json)
}

// Workspace & Commands

///|
pub fn workspace_open(params_json : String) -> String {
  call_method("workspace.open", params_json)
}

///|
pub fn workspace_tabs() -> String {
  call_method("workspace.tabs", "{}")
}

///|
pub fn commands_list() -> String {
  call_method("commands.list", "{}")
}

///|
pub fn commands_run(command : String) -> String {
  call_method("commands.run", "{\"command\":\"" + json_escape(command) + "\"}")
}

// UI & Progress

///|
pub fn view_update(params_json : String) -> String {
  call_method("view.update", params_json)
}

///|
pub fn view_timer(params_json : String) -> String {
  call_method("view.timer", params_json)
}

///|
pub fn view_presence(params_json : String) -> String {
  call_method("view.presence", params_json)
}

///|
pub fn progress_set(params_json : String) -> String {
  call_method("progress.set", params_json)
}

///|
pub fn progress_clear() -> String {
  progress_set("{\"label\":\"\",\"current\":null,\"total\":null}")
}
