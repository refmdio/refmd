//! Embeds the official plugins in the desktop client when they have been
//! built (docs/plugins.md, section 8): `cargo build --release --target
//! wasm32-wasip1` in `plugins/`. Without them the client still
//! builds, and looks for the modules at run time instead.
//!
//! Also embeds the manifest of the web client's font subsets when they have
//! been built (`mix refmd.web_fonts`, docs/technology.md, section 3.2),
//! from `REFMD_WEB_FONTS` or `priv/static/fonts/web`. Without it the web
//! client shows Latin text only. Likewise the manifest of the official
//! plugins the web client fetches (`mix refmd.web_plugins`), from
//! `REFMD_WEB_PLUGINS` or `priv/static/plugins/web`.

use std::path::PathBuf;

const PLUGINS: [&str; 8] = [
    "refmd_plugin_bases",
    "refmd_plugin_canvas",
    "refmd_plugin_converter",
    "refmd_plugin_journal",
    "refmd_plugin_math",
    "refmd_plugin_mermaid",
    "refmd_plugin_pdf",
    "refmd_plugin_slides",
];

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("../../plugins/target/wasm32-wasip1/release");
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
    embed_manifest(
        &out,
        "REFMD_WEB_FONTS",
        "fonts/web",
        "web_fonts.json",
        b"{\"subsets\":[]}",
    );
    embed_manifest(
        &out,
        "REFMD_WEB_PLUGINS",
        "plugins/web",
        "web_plugins.json",
        b"{\"plugins\":[]}",
    );
    let build_sha = std::env::var("REFMD_BUILD_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "--short=8", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "dev".to_owned());
    println!("cargo::rerun-if-env-changed=REFMD_BUILD_SHA");
    println!("cargo::rustc-env=REFMD_BUILD_SHA={build_sha}");
    #[cfg(target_os = "windows")]
    {
        println!("cargo::rerun-if-changed=assets/windows/refmd.rc");
        println!("cargo::rerun-if-changed=assets/icons/icon.ico");
        // gpui-fast-windows embeds the Windows Common Controls v6 / DPI manifest;
        // embed only the application icon here to avoid CVT1100 duplicate MANIFEST.
        embed_resource::compile("assets/windows/refmd.rc", embed_resource::NONE)
            .manifest_required()
            .expect("embed Windows application icon");
    }
}

/// Copies a manifest of files published for the web client to `name`, or
/// writes `empty` if they have not been built.
fn embed_manifest(out: &std::path::Path, variable: &str, path: &str, name: &str, empty: &[u8]) {
    println!("cargo::rerun-if-env-changed={variable}");
    let directory = match std::env::var_os(variable) {
        Some(directory) => PathBuf::from(directory),
        None => PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest directory"))
            .join("../../priv/static")
            .join(path),
    };
    let manifest = directory.join("manifest.json");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let contents = std::fs::read(&manifest).unwrap_or_else(|_| empty.to_vec());
    std::fs::write(out.join(name), contents).expect("write a manifest");
}
