# `refmd-sdk`

Rust SDK for writing [RefMD](https://github.com/refmdio/refmd) Micro-WASI WebAssembly plugins (`wasm32-wasip1` or `wasm32-unknown-unknown`).

## Quick Start

```rust
use refmd_sdk::{Error, Plugin, host};
use serde_json::{Value, json};

#[derive(Default)]
pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => {
                refmd_sdk::log!("Plugin activated!");
                Ok(Value::Null)
            }
            "command.run" => {
                let cmd = params["command"].as_str().unwrap_or_default();
                host::notify("My Plugin", &format!("Hello ({cmd})!"))?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        }
    }
}

refmd_sdk::manifest!(include_str!("../manifest.json"));
refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}
refmd_sdk::plugin!(crate::MyPlugin);
```

Build as a single self-contained `.wasm` for both RefMD Desktop and RefMD Web:

```sh
cargo build --target wasm32-wasip1 --release
```

## Features

- `plugin!` macro exporting `refmd_alloc`, `refmd_dealloc`, and `refmd_handle`
- `manifest!`, `locales!`, `templates!`, and `style!` custom-section macros
- Typed host call wrappers in `refmd_sdk::host` covering all 46 RefMD host API methods (documents, links, history, comments, folders, attachments, CRDT plugin data, credentials, settings, workspace, commands, views, timers, presence, notifications, progress, time, HTTP fetch & streaming)
- `refmd_sdk::log!` writing to Micro-WASI `stderr` (captured in RefMD Settings -> Plugins)

## Test

```sh
cargo test
```

See [docs/plugins.md](https://github.com/refmdio/refmd/blob/main/docs/plugins.md) and [examples/plugins/](https://github.com/refmdio/refmd/tree/main/examples/plugins) for full documentation and multi-language starters.
