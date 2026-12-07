//! The web client's plugin worker (docs/plugins.md, section 7). The page
//! starts one for each plugin it runs.
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() -> Result<(), wasm_bindgen::JsValue> {
    refmd_plugins::worker::start()
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("The plugin worker runs only in a browser.");
    std::process::exit(1);
}
