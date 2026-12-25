//! Layer 1 (`L1_core`) pure Wasmtime runtime benchmarks owned by `refmd-plugins`:
//! uncached & disk-cached plugin module load + instantiation + `plugin.activate`.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-plugins --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

#![cfg(all(feature = "native-runtime", not(target_arch = "wasm32")))]

use std::time::Duration;

use refmd_perf_support::{MetricSpec, emit_durations, json, load_official_wasm, time};
use refmd_plugins::PluginError;
use refmd_plugins::capability::Grants;
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, Runtime};
use serde_json::Value;

struct NoopServices;

impl Services for NoopServices {
    fn engine(&mut self, _method: &str, _params: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }

    fn fetch(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new("denied", "network disabled in L1 bench"))
    }

    fn notify(&mut self, _plugin: &str, _message: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
}

#[test]
#[ignore = "perf measurement"]
fn plugins_wasmtime_runtime_cold_start_bench() {
    let Some(wasm) = load_official_wasm("org.refmd.slides", "refmd_plugin_slides") else {
        println!("WARN: org.refmd.slides .wasm not found; skipping runtime benchmark");
        return;
    };

    let empty_grants = Grants::default();
    let limit = Duration::from_secs(30);

    // 1. Uncached Wasmtime load + instantiate + plugin.activate
    let uncached_runtime = Runtime::new().expect("wasmtime runtime");
    let mut uncached_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let (_, took) = time(|| {
            let lp = uncached_runtime.load(&wasm).expect("load slides");
            let mut inst =
                Instance::new(&uncached_runtime, &lp, empty_grants.clone(), NoopServices)
                    .expect("inst");
            inst.request("plugin.activate", json!({ "grants": [] }), vec![], limit)
                .expect("activate");
        });
        uncached_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "plugins-core",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "plugins.wasm_cold_start_slides_uncached",
            label: "Wasmtime uncached load + instantiate + activate (slides)",
            target: None,
            meta: json!({"wasm_bytes": wasm.len()}),
        },
        uncached_samples,
    );

    // 2. Disk-cached Wasmtime load + instantiate + plugin.activate
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("wasmtime-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cached_runtime = Runtime::with_cache(Some(&cache_dir)).expect("cached runtime");
    let _ = cached_runtime.load(&wasm).expect("prime slides cache");

    let mut cached_samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let (_, took) = time(|| {
            let lp = cached_runtime.load(&wasm).expect("load cached slides");
            let mut inst = Instance::new(&cached_runtime, &lp, empty_grants.clone(), NoopServices)
                .expect("inst");
            inst.request("plugin.activate", json!({ "grants": [] }), vec![], limit)
                .expect("activate");
        });
        cached_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "plugins-core",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "plugins.wasm_cold_start_slides_cached",
            label: "Wasmtime disk-cached load + instantiate + activate (slides)",
            target: None,
            meta: json!({"wasm_bytes": wasm.len()}),
        },
        cached_samples,
    );
}
