# RefMD MoonBit Plugin SDK (`sdk/moonbit`)

Lightweight linear-memory SDK for writing RefMD Micro-WASI plugins in [MoonBit](https://www.moonbitlang.com/) (`moon build --target wasm`).

## Setup

Add `refmdio/plugin_sdk` (path or dependency) to your `moon.mod.json`, and configure your plugin package's `src/moon.pkg.json`:

```json
{
  "import": ["refmdio/plugin_sdk"],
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
  @plugin_sdk.alloc(size)
}

pub fn refmd_dealloc(ptr : Int, size : Int) -> Unit {
  @plugin_sdk.dealloc(ptr, size)
}

pub fn refmd_handle(ptr : Int, len : Int) -> Int64 {
  let req = @plugin_sdk.read_ascii(ptr, len)
  if req.contains("\"plugin.activate\"") {
    @plugin_sdk.log_stderr("MoonBit plugin activated!\n")
    return @plugin_sdk.return_ok("null")
  }
  if req.contains("\"command.run\"") {
    let _ = @plugin_sdk.host_notify("Hello from MoonBit!")
    return @plugin_sdk.return_ok("{\"ok\":true}")
  }
  @plugin_sdk.return_error("not_found", "unknown method")
}
```

Build and pack with `refmd plugin pack` (or see [examples/plugins/moonbit](../../examples/plugins/moonbit)).
