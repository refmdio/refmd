# Plugin Quickstart

RefMD plugins are WebAssembly modules that run unchanged inside a strict sandbox on both Desktop and Web. You can write plugins in **Rust**, **TypeScript / JavaScript**, **AssemblyScript**, **Go / TinyGo**, **Zig**, **C / C++**, or **MoonBit**.

## 1. Scaffold a starter plugin

Install the `refmd` CLI (see [Clients](../getting-started/clients.md)) and generate a starter project:

```sh
refmd plugin init --lang rust my-plugin
cd my-plugin
```

Replace `rust` with any supported language flag:

| `--lang` | Language | Build command |
| --- | --- | --- |
| `rust` | Rust (`refmd-sdk`) | `cargo build --target wasm32-wasip1 --release` |
| `ts` | TypeScript / JavaScript | `npm install && npm run build` |
| `as` | AssemblyScript | `npm install && npm run build` |
| `go` | Go 1.24+ (`GOOS=wasip1`) / TinyGo | `go generate ./...` |
| `zig` | Zig | `make` |
| `c` | C / C++ (`zig cc` / `wasi-sdk`) | `make` |
| `moonbit` | MoonBit | `make` |

See [`sdk/README.md`](../../sdk/README.md) for SDK installation details and per-language build notes.

## 2. Build and inspect the `.wasm` module

Build the starter project using the build command for your language, then verify the packed `.wasm` manifest, custom sections, and requested capabilities:

```sh
refmd plugin inspect path/to/my-plugin.wasm
```

You can also dump the canonical manifest JSON Schema at any time:

```sh
refmd plugin schema
```

## 3. Install and test in RefMD

1. Open RefMD (Desktop or Web) and go to **Settings → Personal plugins**.
2. Click **Install → From file…** and select your compiled `.wasm` file.
3. Review and approve the capabilities your plugin declares (for example, reading documents in a workspace or calling a specific HTTPS origin).
4. Run your plugin's command from the Command Palette (`Ctrl+P` / `Cmd+P`) or open its view.
5. Check diagnostic logs written to `stderr` / `stdout` directly in **Settings → Personal plugins**.

## Next steps

- Full module format, `refmd::call` host API, capabilities, views, and template DSL: [Plugin API Reference](plugin-api.md)
- Language SDKs and parity tests: [`sdk/README.md`](../../sdk/README.md)
- Styling RefMD without code: [Themes](themes.md)
