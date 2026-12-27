//! Layer 1 (`L1_core`) Native Rust engine performance benchmarks
//! (hotpaths, BVA architectural cliffs, document equivalence classes,
//! SQLite EXPLAIN checks, and 10k/20k scale targets).
//!
//! Run with:
//! ```text
//! cargo test -p refmd-engine --features test-support --release --test perf \
//!   -- --ignored --nocapture --test-threads 1
//! ```

#![cfg(all(feature = "test-support", not(target_arch = "wasm32")))]

mod cliffs;
mod common;
mod hotpaths;
mod scale;

pub(crate) use common::*;

pub(crate) fn emit_metric(
    name: &str,
    label: &str,
    samples: Vec<Duration>,
    target_ms: Option<f64>,
    meta: serde_json::Value,
) -> f64 {
    let scenario = match name {
        "engine.create_account_pqc" => Some("create_account_pqc"),
        "engine.fts_insert_10docs" => Some("fts_insert_10docs"),
        "engine.fts_search_200docs" => Some("fts_search_200docs"),
        "engine.device_scope_pqc" => Some("device_scope_pqc"),
        _ => None,
    };
    refmd_perf_support::emit_durations(
        refmd_perf_support::MetricSpec {
            suite: "engine",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario,
            name,
            label,
            target: target_ms,
            meta,
        },
        samples,
    )
}

pub(crate) fn emit_scalar(
    name: &str,
    label: &str,
    unit: &str,
    value: f64,
    target: Option<f64>,
    meta: serde_json::Value,
) {
    let perspective = if matches!(
        name,
        "engine.sqlite_plan_scans"
            | "engine.outbox_depth_scaling"
            | "engine.reopen_scaling_4x"
            | "engine.bva_hot_cache_cliff_ratio"
            | "engine.bva_search_dirty_cliff_ratio"
    ) {
        "invariant"
    } else {
        "component"
    };
    refmd_perf_support::emit_scalar(
        refmd_perf_support::MetricSpec {
            suite: "engine",
            layer: "L1_core",
            perspective,
            platform: "native",
            scenario: None,
            name,
            label,
            target,
            meta,
        },
        unit,
        value,
    );
}
