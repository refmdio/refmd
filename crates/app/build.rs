//! Embeds the official plugins in the desktop client when they have been
//! built (docs/plugins.md, section 7): `cargo build --release --target
//! wasm32-unknown-unknown` in `plugins/`. Without them the client still
//! builds, and looks for the modules at run time instead.
//!
//! Also embeds the manifest of the web client's font subsets when they have
//! been built (`packaging/web-fonts.py`, docs/technology.md, section 3.2),
//! from `REFMD_WEB_FONTS` or `priv/static/fonts/web`. Without it the web
//! client shows Latin text only.

use std::path::PathBuf;

const PLUGINS: [&str; 3] = [
    "refmd_plugin_git",
    "refmd_plugin_math",
    "refmd_plugin_mermaid",
];

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("../../plugins/target/wasm32-unknown-unknown/release");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("output directory"));
    let mut code = String::from("pub const EMBEDDED: &[(&str, &[u8])] = &[\n");
    for name in PLUGINS {
        let path = root.join(format!("{name}.wasm"));
        println!("cargo::rerun-if-changed={}", path.display());
        if path.exists() {
            code.push_str(&format!(
                "    ({name:?}, include_bytes!({:?})),\n",
                path.canonicalize().expect("plugin path")
            ));
        }
    }
    code.push_str("];\n");
    std::fs::write(out.join("official_plugins.rs"), code).expect("write the plugin list");
    web_fonts(&out);
}

fn web_fonts(out: &std::path::Path) {
    println!("cargo::rerun-if-env-changed=REFMD_WEB_FONTS");
    let directory = match std::env::var_os("REFMD_WEB_FONTS") {
        Some(directory) => PathBuf::from(directory),
        None => PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest directory"))
            .join("../../priv/static/fonts/web"),
    };
    let manifest = directory.join("manifest.json");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let contents = std::fs::read(&manifest).unwrap_or_else(|_| b"{\"subsets\":[]}".to_vec());
    std::fs::write(out.join("web_fonts.json"), contents).expect("write the font manifest");
}
