# TypeScript / JavaScript RefMD Plugin

This plugin bundles TypeScript with `esbuild` and packs the bundle into
the `refmd-script` custom section of `refmd-js-runtime.wasm` (RefMD's sandboxed
Boa Micro-WASI JavaScript runtime) using `@refmdio/plugin-sdk`'s `refmd-pack`.

## Setup

1. Obtain `refmd-js-runtime.wasm` (from RefMD releases, or build it from the
   RefMD repository with `cargo build --manifest-path sdk/ts/runtime/Cargo.toml --target wasm32-wasip1 --release`).
2. Save it as `runtime/refmd-js-runtime.wasm`.
3. Install dependencies and build:

```sh
npm install
npm run build
```

This produces `dist/ts.wasm`, which runs on both RefMD Desktop and Web.
