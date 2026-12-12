# py (Python RefMD Plugin)

This project embeds `src/plugin.py` into the `refmd-script` custom section of
`refmd-py-runtime.wasm` (RefMD's sandboxed RustPython Micro-WASI runtime).

## Build

1. Download `refmd-py-runtime.wasm` from RefMD GitHub Releases (or build it
   from the RefMD repository with
   `cargo build --manifest-path plugins/py-runtime/Cargo.toml --target wasm32-wasip1 --release`).
2. Save it at `runtime/refmd-py-runtime.wasm` (or set `REFMD_PY_RUNTIME`).
3. Run:

```sh
python3 tools/pack.py
```

Output: `dist/py.wasm` (single self-contained plugin for Desktop & Web; pure Python only, no native C extensions).
