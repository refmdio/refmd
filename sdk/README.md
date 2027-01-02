# RefMD Plugin SDKs

All official RefMD Micro-WASI plugin SDKs live in this directory.
Every SDK covers all 46 canonical host API methods listed in [`host-api.json`](host-api.json) (verified by `mix refmd.sdk_parity`).
Scaffold a runnable starter plugin for any supported language with `refmd plugin init --lang <lang> <dir>`.

| Directory | Language(s) | Distribution | Test Command | Notes |
| --- | --- | --- | --- | --- |
| [`rust/`](rust/) | Rust | `crates.io`: `refmd-sdk` | `cargo test` | Standalone Cargo crate; full typed host API, custom-section macros |
| [`ts/`](ts/) | TypeScript, JavaScript, AssemblyScript | `npm`: `@refmdio/sdk` | `npm test` | Full typed `host.*` wrappers, `@refmdio/sdk/assembly`, `@refmdio/sdk/pack`, `refmd-pack` CLI, and Boa runtime (`ts/runtime/`) |
| [`go/`](go/) | Go 1.24+ (`GOOS=wasip1`) / TinyGo | Go module: `github.com/refmdio/refmd/sdk/go` | `go test ./...` | Full typed host API + pure-Go `pack` package |
| [`zig/`](zig/) | Zig | `zig fetch` / Git URL (`build.zig.zon`) | `zig build test` | Zero-dependency `wasm32-wasi` SDK covering all host API methods |
| [`c/`](c/) | C / C++ | Single header (`refmd_plugin.h`) | `cc -std=c11 -Wall -Wextra -Werror test_sdk.c -o /tmp/test_sdk && /tmp/test_sdk` | Single-header ABI + `REFMD_METHOD_*` constants & `refmd_call_method` |
| [`moonbit/`](moonbit/) | MoonBit | MoonBit module (`refmdio/sdk`) | `moon test` | Linear-memory `--target wasm` helpers + all host API wrappers |

## Starter Projects & Build Commands

Generate a starter project in any supported language with `refmd plugin init --lang <lang> <dir>` (templates live in `crates/cli/templates/plugins/`):

| `--lang` | Language | Build command | Typical `.wasm` size | Notes |
| --- | --- | --- | --- | --- |
| `rust` | Rust (`refmd-sdk`) | `cargo build --target wasm32-wasip1 --release` | ~80–300 KB | Recommended for complex plugins & full official SDK helpers |
| `go` | Go 1.24+ (`GOOS=wasip1`) / TinyGo | `go generate ./...` | ~4.5 MB (TinyGo: ~150–300 KB) | Zero-CLI pure-Go packer in `cmd/pack/main.go`; see generated `README.md` for TinyGo |
| `ts` | TypeScript / JavaScript | `npm install && npm run build` | ~4.4 MB | Bundles with `esbuild` into `refmd-js-runtime.wasm` (`refmd-script` section) |
| `as` | AssemblyScript | `npm install && npm run build` | ~10–50 KB | TypeScript syntax compiled directly to tiny native Wasm |
| `zig` | Zig | `make` | ~3–40 KB | Tiny zero-dependency `wasm32-wasi` binary |
| `c` | C / C++ (`zig cc` / `wasi-sdk`) | `make` | ~5–100 KB | C11 reactor module with `fprintf(stderr, ...)` diagnostic logs |
| `moonbit` | MoonBit | `make` | ~15–60 KB | Linear-memory `--target wasm` with dedicated scratch arena |

## Prebuilt Script Runtime (TypeScript / JavaScript)

`refmd-js-runtime.wasm` (Boa on Micro-WASI) is published on RefMD Plugin SDK GitHub Releases (`sdk-v*`), or can be built locally from this repository:

```sh
cargo build --manifest-path sdk/ts/runtime/Cargo.toml --target wasm32-wasip1 --release
```

## Validating & Inspecting Any Plugin

```sh
refmd plugin inspect path/to/your-plugin.wasm
```

For full protocol, capability, view, and Micro-WASI specifications, see
[`docs/developers/plugin-api.md`](../docs/developers/plugin-api.md) and run `refmd plugin schema` for the
canonical manifest JSON Schema.

## Parity Check

```sh
mix refmd.sdk_parity
```
