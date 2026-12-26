//! Layer 1 (`L1_core`) pure Wasmtime plugin-host runtime benchmarks owned by
//! `refmd-plugins`: uncached & disk-cached module load + instantiation +
//! `plugin.activate`, host<->guest RPC dispatch roundtrip, and 100 KiB SVG
//! sanitization — completely self-contained with an in-tree synthetic WASM
//! guest module (zero coupling to external plugin packages).
//!
//! Run with:
//! ```text
//! cargo test -p refmd-plugins --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

#![cfg(all(feature = "native-runtime", not(target_arch = "wasm32")))]

use std::hint::black_box;
use std::time::Duration;

use refmd_perf_support::{MetricSpec, emit_durations, json, time};
use refmd_plugins::PluginError;
use refmd_plugins::capability::{Capability, Grants};
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, Runtime};
use serde_json::Value;

const SYNTHETIC_MANIFEST: &str = r#"{\"id\": \"org.refmd.synthetic.bench\", \"name\": \"Synthetic Bench\", \"version\": \"1.0.0\", \"publisher\": \"RefMD\", \"format\": 1, \"capabilities\": [\"notifications\"]}"#;

/// Self-contained synthetic WASM guest compiled in-memory from WAT:
/// implements `refmd_alloc`, `refmd_dealloc`, and `refmd_handle` forwarding
/// payloads through the host `refmd::call` import.
fn synthetic_guest_wasm() -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
          (import "refmd" "call" (func $call (param i32 i32) (result i64)))
          (memory (export "memory") 1)
          (global $next (mut i32) (i32.const 1024))
          (func (export "refmd_alloc") (param $size i32) (result i32)
            (local $pointer i32)
            global.get $next
            local.set $pointer
            global.get $next
            local.get $size
            i32.add
            global.set $next
            (block
              (loop
                global.get $next
                memory.size
                i32.const 65536
                i32.mul
                i32.le_u
                br_if 1
                i32.const 1
                memory.grow
                i32.const -1
                i32.eq
                if
                  unreachable
                end
                br 0))
            local.get $pointer)
          (func (export "refmd_dealloc") (param i32 i32))
          (func (export "refmd_handle") (param $pointer i32) (param $length i32) (result i64)
            local.get $pointer
            local.get $length
            call $call)
          (@custom "refmd-plugin" "{SYNTHETIC_MANIFEST}"))"#
    ))
    .expect("compile synthetic guest WAT")
}

struct BenchServices;

impl Services for BenchServices {
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        Ok(match method {
            "plugin.activate" => json!({ "ok": true }),
            "documents.list" => json!([]),
            "document.get" => json!({ "document": params["document"], "text": "# Bench" }),
            _ => Value::Null,
        })
    }

    fn fetch(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new("denied", "network disabled in L1 bench"))
    }

    fn notify(&mut self, _plugin: &str, _message: &Value) -> Result<Value, PluginError> {
        Ok(json!("shown"))
    }
}

fn synthetic_svg_100kib() -> String {
    let mut svg = String::with_capacity(104 * 1024);
    svg.push_str(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 800">"#);
    let mut idx = 0usize;
    while svg.len() < 100 * 1024 {
        idx += 1;
        svg.push_str(&format!(
            r##"<g id="node-{idx}" onclick="alert(1)"><rect x="{x}" y="{y}" width="120" height="40" fill="#2d3748" rx="4"/><text x="{tx}" y="{ty}" font-size="12">Stage {idx}</text></g>"##,
            x = (idx * 17) % 1000,
            y = (idx * 29) % 700,
            tx = (idx * 17) % 1000 + 8,
            ty = (idx * 29) % 700 + 24,
        ));
    }
    svg.push_str("</svg>");
    svg
}

#[test]
#[ignore = "perf measurement"]
fn plugins_wasmtime_runtime_core_bench() {
    let wasm = synthetic_guest_wasm();
    let grants = Grants([Capability::Notifications].into());
    let limit = Duration::from_secs(30);

    // 1. Uncached Wasmtime load + instantiate + activate
    let uncached_runtime = Runtime::new().expect("wasmtime runtime");
    let mut uncached_samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let (_, took) = time(|| {
            let lp = uncached_runtime.load(&wasm).expect("load synthetic guest");
            let mut inst =
                Instance::new(&uncached_runtime, &lp, grants.clone(), BenchServices).expect("inst");
            inst.request("notify", json!({ "text": "activate" }), vec![], limit)
                .expect("dispatch");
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
            name: "plugins.wasm_cold_start_uncached",
            label: "Wasmtime uncached load + instantiate + dispatch (synthetic guest)",
            target: None,
            meta: json!({"wasm_bytes": wasm.len()}),
        },
        uncached_samples,
    );

    // 2. Disk-cached Wasmtime load + instantiate + dispatch
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("wasmtime-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cached_runtime = Runtime::with_cache(Some(&cache_dir)).expect("cached runtime");
    let _ = cached_runtime.load(&wasm).expect("prime cache");

    let mut cached_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        let (_, took) = time(|| {
            let lp = cached_runtime.load(&wasm).expect("load cached synthetic");
            let mut inst =
                Instance::new(&cached_runtime, &lp, grants.clone(), BenchServices).expect("inst");
            inst.request("notify", json!({ "text": "activate" }), vec![], limit)
                .expect("dispatch");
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
            name: "plugins.wasm_cold_start_cached",
            label: "Wasmtime disk-cached load + instantiate + dispatch (synthetic guest)",
            target: None,
            meta: json!({"wasm_bytes": wasm.len()}),
        },
        cached_samples,
    );

    // 3. Steady-state host<->guest dispatch roundtrip (10x batched)
    let lp = cached_runtime.load(&wasm).expect("load for roundtrip");
    let mut inst =
        Instance::new(&cached_runtime, &lp, grants.clone(), BenchServices).expect("inst");
    for _ in 0..5 {
        let _ = black_box(
            inst.request("notify", json!({ "text": "warm" }), vec![], limit)
                .expect("warm dispatch"),
        );
    }
    let mut dispatch_samples = Vec::with_capacity(30);
    for _ in 0..30 {
        let (_, took) = time(|| {
            for _ in 0..10 {
                let res = black_box(
                    inst.request("notify", json!({ "text": "ping" }), vec![], limit)
                        .expect("dispatch"),
                );
                assert_eq!(res, json!("shown"));
            }
        });
        dispatch_samples.push(took / 10);
    }
    emit_durations(
        MetricSpec {
            suite: "plugins-core",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "plugins.host_dispatch_roundtrip",
            label: "Wasmtime host<->guest RPC dispatch roundtrip (10x batched)",
            target: None,
            meta: json!({"wasm_bytes": wasm.len(), "batch": 10}),
        },
        dispatch_samples,
    );

    // 4. SVG sanitizer on 100 KiB payload with mixed safe nodes & stripped handlers
    let svg = synthetic_svg_100kib();
    for _ in 0..3 {
        let clean = black_box(refmd_plugins::sanitize::sanitize_svg(&svg).expect("sanitize"));
        assert!(!clean.contains("onclick"));
    }
    let mut svg_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time(|| {
            let clean = black_box(
                refmd_plugins::sanitize::sanitize_svg(black_box(&svg)).expect("sanitize"),
            );
            assert!(!clean.contains("onclick"));
        });
        svg_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "plugins-core",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "plugins.svg_sanitize_100kib",
            label: "refmd_plugins::sanitize::sanitize_svg(100 KiB SVG)",
            target: None,
            meta: json!({"bytes": svg.len()}),
        },
        svg_samples,
    );
}
