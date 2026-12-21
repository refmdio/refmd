# RefMD Plugin SDKs

All official RefMD Micro-WASI plugin SDKs live in this directory.
Every SDK covers all 34 canonical host API methods listed in [`host-api.json`](host-api.json) (verified by `mix refmd.sdk_parity`).
Complete runnable starters for every language are in [`examples/plugins/`](../examples/plugins/).

| Directory | Language(s) | Distribution | Test Command | Notes |
| --- | --- | --- | --- | --- |
| [`rust/`](rust/) | Rust | `crates.io`: `refmd-sdk` | `cargo test` | Standalone Cargo crate; full typed host API, custom-section macros |
| [`ts/`](ts/) | TypeScript, JavaScript, AssemblyScript | `npm`: `@refmdio/sdk` | `npm test` | Full typed `host.*` wrappers, `@refmdio/sdk/assembly`, `@refmdio/sdk/pack`, `refmd-pack` CLI, and Boa runtime (`ts/runtime/`) |
| [`go/`](go/) | Go 1.24+ (`GOOS=wasip1`) / TinyGo | Go module: `github.com/refmdio/refmd/sdk/go` | `go test ./...` | Full typed host API + pure-Go `pack` package |
| [`zig/`](zig/) | Zig | `zig fetch` / Git URL (`build.zig.zon`) | `zig build test` | Zero-dependency `wasm32-wasi` SDK covering all host API methods |
| [`c/`](c/) | C / C++ | Single header (`refmd_plugin.h`) | `cc -std=c11 -Wall -Wextra -Werror test_sdk.c -o /tmp/test_sdk && /tmp/test_sdk` | Single-header ABI + `REFMD_METHOD_*` constants & `refmd_call_method` |
| [`moonbit/`](moonbit/) | MoonBit | MoonBit module (`refmdio/sdk`) | `moon test` | Linear-memory `--target wasm` helpers + all host API wrappers |

## Parity Check

```sh
mix refmd.sdk_parity
```
