//! Embeds prebuilt official plugins in the desktop client when
//! `REFMD_BUNDLED_PLUGINS_DIR` is set to a directory containing their
//! `wasm32-wasip1` `.wasm` modules. Without it the client still builds cleanly
//! with no bundled plugins and looks up `REFMD_PLUGIN_DIR` at run time.
//!
//! Also embeds the manifest of the web client's font subsets when
//! `REFMD_WEB_FONTS` is set (`mix refmd.web_fonts`, docs/technology.md,
//! section 3.2). Without it the web client shows Latin text only. Likewise
//! the manifest of the official plugins the web client fetches
//! (`mix refmd.web_plugins`) when `REFMD_WEB_PLUGINS` is set.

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
    println!("cargo::rerun-if-env-changed=REFMD_BUNDLED_PLUGINS_DIR");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("output directory"));
    let mut code = String::from("pub const EMBEDDED: &[(&str, &[u8])] = &[\n");
    if let Some(root) = std::env::var_os("REFMD_BUNDLED_PLUGINS_DIR").filter(|v| !v.is_empty()) {
        let root = PathBuf::from(root);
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
    }
    code.push_str("];\n");
    std::fs::write(out.join("official_plugins.rs"), code).expect("write the plugin list");
    embed_manifest(
        &out,
        "REFMD_WEB_FONTS",
        "web_fonts.json",
        b"{\"subsets\":[]}",
    );
    embed_manifest(
        &out,
        "REFMD_WEB_PLUGINS",
        "web_plugins.json",
        b"{\"plugins\":[]}",
    );
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        build_web_syntaxes(&out);
    }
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

/// Copies a manifest of files published for the web client to `name` when
/// `variable` is set, or writes `empty` otherwise.
fn embed_manifest(out: &std::path::Path, variable: &str, name: &str, empty: &[u8]) {
    println!("cargo::rerun-if-env-changed={variable}");
    let contents = match std::env::var_os(variable) {
        Some(directory) if !directory.is_empty() => {
            let manifest = PathBuf::from(directory).join("manifest.json");
            println!("cargo::rerun-if-changed={}", manifest.display());
            std::fs::read(&manifest).unwrap_or_else(|_| empty.to_vec())
        }
        _ => empty.to_vec(),
    };
    std::fs::write(out.join(name), contents).expect("write a manifest");
}

/// Core Markdown and programming language syntaxes bundled into the Web client.
/// Desktop keeps syntect's full default collection; Web trims legacy/niche
/// grammars (ActionScript, AppleScript, ASP, MATLAB, OCaml, Objective-C, PHP,
/// etc.) to keep the compressed initial WASM download well under 10 MiB.
const WEB_SYNTAXES: &[&str] = &[
    "Plain Text",
    "Markdown",
    "MultiMarkdown",
    "Bourne Again Shell (bash)",
    "commands-builtin-shell-bash",
    "Shell-Unix-Generic",
    "Rust",
    "Python",
    "Regular Expressions (Python)",
    "JavaScript",
    "Regular Expressions (Javascript)",
    "JSON",
    "YAML",
    "HTML",
    "CSS",
    "C",
    "C++",
    "C#",
    "Java",
    "JavaDoc",
    "Go",
    "Lua",
    "Ruby",
    "SQL",
    "Diff",
    "Makefile",
    "XML",
    "Regular Expression",
];

fn build_web_syntaxes(out: &std::path::Path) {
    let defaults = syntect::parsing::SyntaxSet::load_defaults_newlines().into_builder();
    let plain_contexts = defaults
        .syntaxes()
        .iter()
        .find(|s| s.name == "Plain Text")
        .expect("Plain Text syntax")
        .contexts
        .clone();
    let mut builder = syntect::parsing::SyntaxSetBuilder::new();
    for syntax in defaults.syntaxes() {
        if WEB_SYNTAXES.contains(&syntax.name.as_str()) {
            builder.add(syntax.clone());
        } else {
            // Preserve syntax_index slots referenced by `ContextReference::Direct`
            // inside kept syntaxes while replacing trimmed grammars with tiny
            // hidden stubs (~85 bytes each).
            let mut stub = syntax.clone();
            stub.file_extensions.clear();
            stub.first_line_match = None;
            stub.hidden = true;
            stub.variables.clear();
            stub.contexts = plain_contexts.clone();
            builder.add(stub);
        }
    }
    let set = builder.build();
    syntect::dumps::dump_to_uncompressed_file(&set, out.join("web_syntaxes.packdump"))
        .expect("write bundled web syntax set");
}
