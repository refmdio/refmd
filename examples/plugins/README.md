# RefMD Multi-Language Plugin Examples

Every directory here is a complete, runnable RefMD Micro-WASI plugin starter.
The same source files are embedded into `refmd plugin init --lang <lang>` so
these examples and the CLI scaffold never drift.

| Directory | Language | Build command | Typical `.wasm` size | Notes |
| --- | --- | --- | --- | --- |
| [`rust/`](rust/) | Rust (`refmd-plugin-sdk`) | `cargo build --target wasm32-wasip1 --release` | ~80–300 KB | Recommended for complex plugins & full official SDK helpers |
| [`go/`](go/) | Go 1.24+ (`GOOS=wasip1`) / TinyGo | `go generate ./...` | ~4.5 MB (TinyGo: ~150–300 KB) | Zero-CLI pure-Go packer in `cmd/pack/main.go`; see `go/README.md` for TinyGo |
| [`ts/`](ts/) | TypeScript / JavaScript | `npm install && npm run build` | ~4.4 MB | Bundles with `esbuild` into `refmd-js-runtime.wasm` (`refmd-script` section) |
| [`as/`](as/) | AssemblyScript | `npm install && npm run build` | ~10–50 KB | TypeScript syntax compiled directly to tiny native Wasm |
| [`zig/`](zig/) | Zig | `make` | ~3–40 KB | Tiny zero-dependency `wasm32-wasi` binary |
| [`c/`](c/) | C / C++ (`zig cc` / `wasi-sdk`) | `make` | ~5–100 KB | C11 reactor module with `fprintf(stderr, ...)` diagnostic logs |
| [`moonbit/`](moonbit/) | MoonBit | `make` | ~15–60 KB | Linear-memory `--target wasm` with dedicated scratch arena |
| [`sample/`](sample/) | Rust (full showcase) | `cargo build --release --target wasm32-wasip1` | ~200 KB | Exercises every contribution type (views, panes, decorations, commands, import/export); also used by `crates/app` desktop tests |

## Prebuilt Script Runtime (TypeScript / JavaScript)

`refmd-js-runtime.wasm` (Boa on Micro-WASI) is published on RefMD GitHub Releases alongside the official plugins, or can be built locally from this repository:

```sh
cargo build --manifest-path sdk/ts/runtime/Cargo.toml --target wasm32-wasip1 --release
```

## Validating & Inspecting Any Plugin

```sh
refmd plugin inspect path/to/your-plugin.wasm
```

For full protocol, capability, view, and Micro-WASI specifications, see
[`docs/plugins.md`](../../docs/plugins.md) and
[`docs/plugins/manifest.schema.json`](../../docs/plugins/manifest.schema.json).
