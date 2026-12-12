# ts (TypeScript RefMD Plugin)

This project bundles TypeScript with `esbuild` and embeds `dist/bundle.js` into
the `refmd-script` custom section of `refmd-js-runtime.wasm` (RefMD's sandboxed
Boa Micro-WASI JavaScript runtime).

## Build

1. Obtain `refmd-js-runtime.wasm` (from RefMD releases, or build it from the
   RefMD repository with `cargo build --manifest-path plugins/js-runtime/Cargo.toml --target wasm32-wasip1 --release`).
2. Save it as `runtime/refmd-js-runtime.wasm` (or set `REFMD_JS_RUNTIME`).
3. Run:

```sh
npm install
npm run build
```

Output: `dist/ts.wasm` (single self-contained plugin for Desktop & Web).
