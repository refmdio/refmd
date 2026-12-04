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
    fn documents_list(&mut self, _: Option<&str>) -> Result<Value, PluginError> {
        Ok(Value::Array(vec![]))
    }
    fn document_create(&mut self, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn document_get(&mut self, _: &str) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
    fn document_edit(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
    fn data_get(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn data_set(&mut self, _: &str, _: &Value, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
    fn credential_get(&mut self, _: &str, _: &str) -> Result<Value, PluginError> {
        Err(PluginError::denied("none"))
    }
    fn credential_set(&mut self, _: &str, _: &str, _: Option<&str>) -> Result<Value, PluginError> {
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
