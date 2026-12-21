# RefMD C / C++ Single-Header Plugin SDK (`sdk/c/refmd_plugin.h`)

Single-header C11 / C++ SDK with `REFMD_METHOD_*` constants and `refmd_call_method` covering all 34 RefMD host API methods (`../host-api.json`).

Drop `refmd_plugin.h` into your project, define `REFMD_PLUGIN_IMPLEMENTATION` in one source file, and compile with `zig cc` or `wasi-sdk`:

```sh
zig cc --target=wasm32-wasi -mexec-model=reactor -Os -Ipath/to/sdk/c plugin.c -o dist/raw.wasm
```

## Test

```sh
cc -std=c11 -Wall -Wextra -Werror test_sdk.c -o /tmp/test_sdk && /tmp/test_sdk
```
