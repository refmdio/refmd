# RefMD Zig Plugin SDK (`sdk/zig`)

Zero-dependency `wasm32-wasi` SDK covering all 34 RefMD host API methods (`../host-api.json`).

Fetch a versioned SDK release tarball directly via `zig fetch --save`:

```sh
zig fetch --save https://github.com/refmdio/refmd/releases/download/sdk-v0.0.0/refmd-zig-sdk-v0.0.0.tar.gz
```

Or compile standalone with `zig build-exe src/main.zig -target wasm32-wasi -fno-entry -rdynamic -O ReleaseSmall`.

## Test

```sh
zig build test
```
