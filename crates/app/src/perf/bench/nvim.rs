//! Layer 2 (`L2_ui_plugins` / `suite: "nvim"`) benchmarks strictly owned by
//! Desktop Neovim WASI (`DesktopNvim` running `priv/static/nvim/nvim-opt.wasm`).
//!
//! Run with:
//! ```text
//! cargo test -p app --features desktop --release --lib perf::bench::nvim:: \
//!   -- --ignored --nocapture --test-threads 1
//! ```

use std::time::{Duration, Instant};

use refmd_perf_support::{MetricSpec, emit_durations, json};

use crate::desktop::nvim::{DesktopNvim, extract_runtime};
use crate::perf::bench::{large_markdown_doc, repo_root};
use crate::shared::nvim::NvimEvent;

fn emit_nvim(
    name: &str,
    label: &str,
    samples: Vec<Duration>,
    target: Option<f64>,
    meta: refmd_perf_support::Value,
) {
    emit_durations(
        MetricSpec {
            suite: "nvim",
            layer: "L2_ui_plugins",
            perspective: "component",
            platform: "desktop",
            scenario: None,
            name,
            label,
            target,
            meta,
        },
        samples,
    );
}

#[test]
#[ignore = "perf measurement"]
fn nvim_wasi_benchmarks() {
    let nvim_dir = repo_root().join("priv/static/nvim");
    let wasm = nvim_dir.join("nvim-opt.wasm");
    let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
    assert!(
        wasm.exists() && runtime_tar.exists(),
        "Neovim WASI assets missing at {}",
        nvim_dir.display()
    );

    let tmp = tempfile::tempdir().unwrap();
    extract_runtime(&runtime_tar, tmp.path()).unwrap();

    // 1. Cold start to `NvimEvent::Ready` (1 warmup + 3 measured boots)
    {
        let warm = DesktopNvim::start(&wasm, tmp.path()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if matches!(
                warm.recv_event(Duration::from_millis(200)),
                Some(NvimEvent::Ready)
            ) {
                break;
            }
        }
    }
    let mut boot_samples = Vec::with_capacity(3);
    let mut active_nvim = None;
    for i in 0..3 {
        let t0 = Instant::now();
        let nvim = DesktopNvim::start(&wasm, tmp.path()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ready = false;
        while Instant::now() < deadline {
            match nvim.recv_event(Duration::from_millis(200)) {
                Some(NvimEvent::Ready) => {
                    ready = true;
                    break;
                }
                Some(NvimEvent::Error(e)) => panic!("nvim error on boot: {e}"),
                _ => {}
            }
        }
        assert!(ready, "nvim-wasm did not reach Ready");
        boot_samples.push(t0.elapsed());
        if i == 2 {
            active_nvim = Some(nvim);
        }
    }
    emit_nvim(
        "nvim.wasi_cold_start",
        "Neovim WASI (nvim-opt.wasm) cold start to Ready",
        boot_samples,
        None,
        json!({"wasm_bytes": std::fs::metadata(&wasm).map(|m| m.len()).unwrap_or(0)}),
    );

    let nvim = active_nvim.expect("active nvim session");
    let doc_80k = large_markdown_doc(80 * 1024);

    // 2. Sync 80 KiB Markdown buffer (2 warmups + 10 samples)
    for _ in 0..2 {
        nvim.sync_text(&doc_80k, Some((1, 0)));
        while nvim.recv_event(Duration::from_millis(60)).is_some() {}
    }
    let mut sync_samples = Vec::with_capacity(10);
    for i in 0..10 {
        let variant = format!("{doc_80k}\n<!-- sync-{i} -->\n");
        let t0 = Instant::now();
        nvim.sync_text(&variant, Some((1, 0)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(
                nvim.recv_event(Duration::from_millis(50)),
                Some(NvimEvent::StateChanged(_)) | None
            ) {
                break;
            }
        }
        sync_samples.push(t0.elapsed());
    }
    emit_nvim(
        "nvim.sync_text_80kib",
        "Neovim WASI sync_text(80 KiB Markdown buffer)",
        sync_samples,
        None,
        json!({"bytes": doc_80k.len()}),
    );

    // 3. Insert-mode keystroke roundtrip on 80 KiB buffer (2 warmups + 20 samples)
    nvim.sync_text(&doc_80k, Some((1, 0)));
    while nvim.recv_event(Duration::from_millis(60)).is_some() {}
    nvim.send_input("i");
    while nvim.recv_event(Duration::from_millis(60)).is_some() {}

    for _ in 0..2 {
        nvim.send_input("w");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(
                nvim.recv_event(Duration::from_millis(50)),
                Some(NvimEvent::BufferTextChanged(_))
            ) {
                break;
            }
        }
    }

    let mut key_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = Instant::now();
        nvim.send_input("a");
        let mut got_change = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match nvim.recv_event(Duration::from_millis(50)) {
                Some(NvimEvent::BufferTextChanged(t)) if t.len() >= doc_80k.len() => {
                    got_change = true;
                    break;
                }
                Some(NvimEvent::Error(e)) => panic!("nvim keystroke error: {e}"),
                _ => {}
            }
        }
        assert!(
            got_change,
            "nvim did not emit BufferTextChanged on keystroke"
        );
        key_samples.push(t0.elapsed());
    }
    emit_nvim(
        "nvim.keystroke_roundtrip_80kib",
        "Neovim WASI keystroke -> BufferTextChanged (80 KiB doc)",
        key_samples,
        Some(16.67),
        json!({"bytes": doc_80k.len()}),
    );
}
