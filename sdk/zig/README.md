# RefMD Zig Plugin SDK (`sdk/zig`)

Fetch directly from GitHub via `zig fetch --save`:

```sh
zig fetch --save git+https://github.com/refmdio/refmd#main
```

Or compile standalone with `zig build-exe src/main.zig -target wasm32-wasi -fno-entry -rdynamic -O ReleaseSmall`.
