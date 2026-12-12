# `refmd-plugin-sdk` (Python)

Type stubs (`refmd.pyi`) and zero-dependency WebAssembly custom-section packer (`refmd-py-pack`) for [RefMD](https://github.com/refmdio/refmd) Python Micro-WASI plugins.

## Usage

```python
import refmd

def handle(method, params):
    if method == "plugin.activate":
        refmd.log("Python plugin activated!")
        return None
    if method == "command.run":
        refmd.call("notifications.show", {"title": "Hello", "body": "From Python!"})
        return {"ok": True}
    raise ValueError(f"unknown method: {method}")
```

Pack into `refmd-py-runtime.wasm` (published on RefMD GitHub Releases):

```sh
pip install refmd-plugin-sdk
refmd-py-pack runtime/refmd-py-runtime.wasm \
  --manifest manifest.json \
  --script src/plugin.py \
  --locales-dir locales \
  -o dist/my-plugin.wasm
```
