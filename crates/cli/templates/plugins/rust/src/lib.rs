use refmd_plugin_sdk::{Error, Plugin, host};
use serde_json::{Value, json};

#[derive(Default)]
pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => {
                refmd_plugin_sdk::log!("Rust Micro-WASI plugin activated!");
                Ok(Value::Null)
            }
            "command.run" => {
                let cmd = params["command"].as_str().unwrap_or_default();
                host::notify("RefMD Rust Plugin", &format!("Hello from Rust plugin ({cmd})!"))?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        }
    }
}

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));
refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}
refmd_plugin_sdk::plugin!(crate::MyPlugin);
