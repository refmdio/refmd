//! Runs the official plugins, when they have been built, in the native
//! runtime: `cargo build --release --target wasm32-wasip1` in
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
        "{}/../../plugins/target/wasm32-wasip1/release/{name}.wasm",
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
    let custom_dark = instance
        .request(
            "render",
            json!({
                "source": "flowchart LR\n  A[Start] --> B[End]",
                "theme": {
                    "mode": "dark",
                    "colors": {
                        "background": "#1e1e2e",
                        "foreground": "#cdd6f4",
                        "muted": "#a6adc8",
                        "accent": "#89b4fa",
                        "border": "#45475a"
                    }
                }
            }),
            vec![],
            Duration::from_secs(5),
        )
        .unwrap();
    let dark_clean = sanitize_svg(custom_dark["svg"].as_str().unwrap()).unwrap();
    assert!(dark_clean.contains("Start"));
    assert!(
        dark_clean.contains("#cdd6f4") || dark_clean.contains("rgb(205, 214, 244)"),
        "expected custom dark foreground after sanitization"
    );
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
    let dark = instance
        .request(
            "render",
            json!({
                "source": r"\frac{a}{b} + \color{#ff0000}{x}",
                "theme": {
                    "mode": "dark",
                    "colors": {
                        "background": "#1e1e2e",
                        "foreground": "#a6e3a1"
                    }
                }
            }),
            vec![],
            Duration::from_secs(5),
        )
        .unwrap();
    let dark_clean = sanitize_svg(dark["svg"].as_str().unwrap()).unwrap();
    assert!(dark_clean.contains("rgb(166,227,161)"));
    assert!(dark_clean.contains("rgb(255,0,0)"));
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

#[test]
fn every_official_plugin_locale_catalog_has_matching_keys() {
    use std::collections::{BTreeMap, BTreeSet};

    fn collect_dollar_keys(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) => {
                if let Some(key) = text.strip_prefix('$')
                    && !key.is_empty()
                {
                    out.push(key.to_owned());
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_dollar_keys(item, out);
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    collect_dollar_keys(item, out);
                }
            }
            _ => {}
        }
    }

    let plugins_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut checked = 0usize;
    for entry in std::fs::read_dir(&plugins_dir).expect("read plugins/") {
        let plugin_dir = entry.expect("dir entry").path();
        let locales_dir = plugin_dir.join("locales");
        if !locales_dir.is_dir() {
            continue;
        }
        let mut catalogs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for file in std::fs::read_dir(&locales_dir).expect("read locales/") {
            let path = file.expect("locale entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let lang = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("lang stem")
                .to_owned();
            let raw = std::fs::read_to_string(&path).expect("read locale json");
            let map: BTreeMap<String, String> = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
            catalogs.insert(lang, map.into_keys().collect());
        }
        let en = catalogs
            .get("en")
            .unwrap_or_else(|| panic!("missing en.json in {}", locales_dir.display()));
        for (lang, keys) in &catalogs {
            assert_eq!(
                keys,
                en,
                "locale keys mismatch in {} ({lang}.json vs en.json)",
                locales_dir.display()
            );
        }
        let manifest_path = plugin_dir.join("manifest.json");
        if manifest_path.is_file() {
            let manifest: Value =
                serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("manifest"))
                    .expect("valid manifest.json");
            let mut refs = Vec::new();
            collect_dollar_keys(&manifest, &mut refs);
            for key in refs {
                assert!(
                    en.contains(&key),
                    "manifest key ${key} in {} missing from locales/en.json",
                    manifest_path.display()
                );
            }
        }
        checked += 1;
    }
    assert!(
        checked >= 8,
        "expected all 8 official plugins with locales/ catalogs, found {checked}"
    );
}

#[test]
fn every_official_plugin_manifest_declares_schema_and_static_schema_matches() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let docs_schema = std::fs::read_to_string(root.join("docs/plugins/manifest.schema.json"))
        .expect("docs schema");
    let static_schema =
        std::fs::read_to_string(root.join("priv/static/schemas/plugin-manifest-v1.json"))
            .expect("static schema");
    assert_eq!(
        docs_schema, static_schema,
        "priv/static/schemas/plugin-manifest-v1.json must match docs/plugins/manifest.schema.json"
    );

    let mut checked = 0usize;
    for entry in std::fs::read_dir(root.join("plugins")).expect("read plugins/") {
        let manifest_path = entry.expect("dir entry").path().join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&manifest_path).expect("read manifest.json");
        let parsed: refmd_plugins::manifest::Manifest = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{} failed Manifest parse: {e}", manifest_path.display()));
        assert_eq!(
            parsed.schema.as_deref(),
            Some("https://app.refmd.io/schemas/plugin-manifest-v1.json"),
            "{} must declare $schema",
            manifest_path.display()
        );
        checked += 1;
    }
    assert!(
        checked >= 8,
        "expected all 8 official plugin manifests, found {checked}"
    );
}
