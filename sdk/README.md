# RefMD Plugin SDKs

All official RefMD Micro-WASI plugin SDKs live in this directory.
Complete runnable starters for every language are in [`examples/plugins/`](../examples/plugins/).

| Directory | Language(s) | Distribution | Notes |
| --- | --- | --- | --- |
| [`rust/`](rust/) | Rust | `crates.io`: `refmd-plugin-sdk` | Workspace member (`Cargo.toml`); full typed host API, macros, and official plugin runtime support |
| [`ts/`](ts/) | TypeScript, JavaScript, AssemblyScript | `npm`: `@refmdio/plugin-sdk` | Includes `@refmdio/plugin-sdk/assembly`, `@refmdio/plugin-sdk/pack`, `refmd-pack` CLI, and the Boa Micro-WASI runtime (`ts/runtime/`) |
| [`go/`](go/) | Go 1.24+ (`GOOS=wasip1`) / TinyGo | Go module: `github.com/refmdio/refmd/sdk/go` | Includes pure-Go `pack` package for embedding custom sections without external tools |
| [`zig/`](zig/) | Zig | `zig fetch` / Git URL (`build.zig.zon`) | Tiny zero-dependency `wasm32-wasi` SDK |
| [`c/`](c/) | C / C++ | Single header (`refmd_plugin.h`) | Works with `zig cc` or `wasi-sdk` |
| [`moonbit/`](moonbit/) | MoonBit | MoonBit module (`refmdio/plugin_sdk`) | Linear-memory `--target wasm` helpers with scratch arena |
