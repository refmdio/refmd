# RefMD MoonBit Plugin SDK (`sdk/moonbit`)

Lightweight linear-memory SDK for writing RefMD Micro-WASI plugins in [MoonBit](https://www.moonbitlang.com/) (`moon build --target wasm`).

## Setup

Add `refmdio/sdk` (path or dependency) to your `moon.mod.json`, and configure your plugin package's `src/moon.pkg.json`:

```json
{
  "import": ["refmdio/sdk"],
  "link": {
    "wasm": {
      "export-memory-name": "memory",
      "exports": ["refmd_alloc", "refmd_dealloc", "refmd_handle"],
      "heap-start-address": 65536
    }
  }
}
```

## Example

```moonbit
pub fn refmd_alloc(size : Int) -> Int {
  @sdk.alloc(size)
}

pub fn refmd_dealloc(ptr : Int, size : Int) -> Unit {
  @sdk.dealloc(ptr, size)
}

pub fn refmd_handle(ptr : Int, len : Int) -> Int64 {
  let req = @sdk.read_ascii(ptr, len)
  if req.contains("\"plugin.activate\"") {
    @sdk.log_stderr("MoonBit plugin activated!\n")
    return @sdk.return_ok("null")
  }
  if req.contains("\"command.run\"") {
    let _ = @sdk.host_notify("MoonBit", "Hello from MoonBit!")
    return @sdk.return_ok("{\"ok\":true}")
  }
  @sdk.return_error("not_found", "unknown method")
}
```

All 34 host API methods from [`../host-api.json`](../host-api.json) are exposed as functions on `@sdk`.

Build and pack with `refmd plugin pack` (or see [examples/plugins/moonbit](../../examples/plugins/moonbit)), and run unit tests with `moon test`.
