//! Runs the official plugins, when they have been built, in the native
//! runtime: `cargo build --release --target wasm32-unknown-unknown` in
//! `plugins/`.

use std::time::Duration;

use refmd_plugins::PluginError;
use refmd_plugins::capability::Grants;
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, Runtime};
use refmd_plugins::sanitize::sanitize_svg;
use serde_json::{Value, json};

struct NoServices;

impl Services for NoServices {
    fn engine(&mut self, method: &str, _: &Value) -> Result<Value, PluginError> {
        match method {
            "documents.list" => Ok(Value::Array(vec![])),
            "document.create" | "data.get" | "data.set" => Ok(Value::Null),
            _ => Err(PluginError::denied("none")),
        }
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
    fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
}

fn module(name: &str) -> Option<Vec<u8>> {
    let path = format!(
        "{}/../../plugins/target/wasm32-unknown-unknown/release/{name}.wasm",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).ok()
}

#[test]
fn the_mermaid_plugin_renders_sanitizable_svg() {
    let Some(module) = module("refmd_plugin_mermaid") else {
        eprintln!("skipped: the official plugins are not built");
        return;
    };
    let cache = std::env::temp_dir().join("refmd-plugin-test-cache");
    let runtime = Runtime::with_cache(Some(&cache)).unwrap();
    let compiled = std::time::Instant::now();
    let plugin = runtime.load(&module).unwrap();
    eprintln!("loaded in {:?}", compiled.elapsed());
    assert_eq!(plugin.manifest.id, "org.refmd.mermaid");
    let mut instance = Instance::new(&runtime, &plugin, Grants::default(), NoServices).unwrap();
    let started = std::time::Instant::now();
    let result = instance
        .request(
            "render",
            json!({ "source": "sequenceDiagram\n  Alice->>Bob: Hello" }),
            vec![],
            Duration::from_secs(5),
        )
        .unwrap();
    let svg = result["svg"].as_str().unwrap();
    let clean = sanitize_svg(svg).unwrap();
    assert!(clean.contains("Alice"));
    eprintln!("rendered in {:?}, {} bytes", started.elapsed(), clean.len());
    assert!(
        instance
            .request(
                "render",
                json!({ "source": "((" }),
                vec![],
                Duration::from_secs(5)
            )
            .is_err()
    );
}

#[test]
fn the_math_plugin_renders_formulas() {
    let Some(module) = module("refmd_plugin_math") else {
        eprintln!("skipped: the official plugins are not built");
        return;
    };
    let cache = std::env::temp_dir().join("refmd-plugin-test-cache");
    let runtime = Runtime::with_cache(Some(&cache)).unwrap();
    let plugin = runtime.load(&module).unwrap();
    assert_eq!(plugin.manifest.id, "org.refmd.math");
    let mut instance = Instance::new(&runtime, &plugin, Grants::default(), NoServices).unwrap();
    let result = instance
        .request(
            "render",
            json!({ "source": r"e^{i\pi} + 1 = 0" }),
            vec![],
            Duration::from_secs(5),
        )
        .unwrap();
    let clean = sanitize_svg(result["svg"].as_str().unwrap()).unwrap();
    assert!(clean.contains("<path"));
}

#[test]
fn the_converter_plugin_exports_and_imports_documents() {
    use base64ct::{Base64, Encoding as _};
    let Some(module) = module("refmd_plugin_converter") else {
        eprintln!("skipped: the official plugins are not built");
        return;
    };
    let limited = refmd_plugins::browser::limit_memory(&module).expect("browser limit_memory");
    assert!(!limited.is_empty());
    let cache = std::env::temp_dir().join("refmd-plugin-test-cache");
    let runtime = Runtime::with_cache(Some(&cache)).unwrap();
    let compiled = std::time::Instant::now();
    let plugin = runtime.load(&module).unwrap();
    eprintln!("converter loaded in {:?}", compiled.elapsed());
    assert_eq!(plugin.manifest.id, "org.refmd.converter");
    let mut instance = Instance::new(&runtime, &plugin, Grants::default(), NoServices).unwrap();
    instance
        .request(
            "plugin.activate",
            json!({ "capabilities": [], "settings": null, "language": "en" }),
            vec![],
            Duration::from_secs(2),
        )
        .expect("converter plugin.activate");

    let sample = "# Hello RefMD\n\nThis is **bold** and `code`.\n\n- item 1\n- item 2\n";
    let mut docx_b64 = String::new();
    for (proc_id, ext) in [
        ("export-html", ".html"),
        ("export-pdf", ".pdf"),
        ("export-docx", ".docx"),
        ("export-epub", ".epub"),
        ("export-latex", ".tex"),
        ("export-typst", ".typ"),
        ("export-odt", ".odt"),
        ("export-rst", ".rst"),
        ("export-txt", ".txt"),
    ] {
        let t0 = std::time::Instant::now();
        let res = instance
            .request(
                "process.export",
                json!({
                    "processor": proc_id,
                    "document": "doc-1",
                    "title": "Sample Note",
                    "text": sample,
                }),
                vec!["doc-1".into()],
                Duration::from_secs(10),
            )
            .unwrap_or_else(|e| panic!("{proc_id} failed: {e}"));
        let name = res["name"].as_str().expect("name");
        assert!(name.ends_with(ext), "{proc_id}: {name}");
        let content = res["content"].as_str().expect("content");
        let bytes = Base64::decode_vec(content).expect("base64");
        eprintln!("{proc_id}: {} bytes in {:?}", bytes.len(), t0.elapsed());
        assert!(!bytes.is_empty());
        if proc_id == "export-docx" {
            docx_b64 = content.to_owned();
        }
    }

    let t0 = std::time::Instant::now();
    let imported = instance
        .request(
            "process.import",
            json!({
                "processor": "import-document",
                "name": "Sample Note.docx",
                "content": docx_b64,
            }),
            vec![],
            Duration::from_secs(10),
        )
        .expect("docx import");
    eprintln!("import-docx in {:?}", t0.elapsed());
    let docs = imported["documents"].as_array().expect("documents");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0]["path"].as_str(), Some("Sample Note"));
    assert!(docs[0]["text"].as_str().unwrap().contains("Hello RefMD"));
}
