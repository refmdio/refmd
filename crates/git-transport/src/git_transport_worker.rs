//! On-demand Web Worker for RefMD's zero-knowledge Git transport (TLS 1.3 +
//! PQC SSHv2 over the WebSocket-to-TCP relay).
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() -> Result<(), wasm_bindgen::JsValue> {
    refmd_git_transport::web_worker::start()
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("The git-transport worker runs only in a browser.");
    std::process::exit(1);
}
