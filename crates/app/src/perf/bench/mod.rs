//! Layer 2 (`L2_ui_plugins`) headless GPUI UI, official plugin HostServices,
//! and Desktop Neovim WASI benchmarks.

use std::time::Duration;

use refmd_perf_support::{MetricSpec, emit_durations};
pub(crate) use refmd_perf_support::{
    is_full_mode, large_markdown_doc, load_official_wasm, repo_root, time,
};

pub(crate) mod nvim;
pub(crate) mod plugins;
pub(crate) mod ui;

pub(crate) fn emit_metric(
    suite: &str,
    name: &str,
    label: &str,
    samples: Vec<Duration>,
    target_ms: Option<f64>,
    meta: serde_json::Value,
) -> f64 {
    let platform = if suite == "plugins" || suite == "nvim" || name.contains("desktop") {
        "desktop"
    } else {
        "shared"
    };
    let perspective = if name.contains("wait_floor") {
        "invariant"
    } else {
        "component"
    };
    emit_durations(
        MetricSpec {
            suite,
            layer: "L2_ui_plugins",
            perspective,
            platform,
            scenario: None,
            name,
            label,
            target: target_ms,
            meta,
        },
        samples,
    )
}
