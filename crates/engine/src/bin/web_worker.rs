//! The web client's engine worker (docs/storage.md, section 3). The page
//! starts it as a module worker; it answers the user interface's requests.
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() -> Result<(), wasm_bindgen::JsValue> {
    refmd_engine::web::worker::start()
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("The web worker runs only in a browser.");
    std::process::exit(1);
}
