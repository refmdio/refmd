# RefMD C / C++ Single-Header Plugin SDK (`sdk/c/refmd_plugin.h`)

Drop `refmd_plugin.h` into your project, define `REFMD_PLUGIN_IMPLEMENTATION` in one source file, and compile with `zig cc` or `wasi-sdk`:

```sh
zig cc --target=wasm32-wasi -mexec-model=reactor -Os -Ipath/to/sdk/c plugin.c -o dist/raw.wasm
```
