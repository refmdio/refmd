//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-nvim-worker`:
//! in-memory WASI virtual filesystem (`Vfs::unpack_tar_gz` on the real
//! `nvim-runtime-min.tar.gz`) and circular ring-buffer read planning.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-nvim-worker --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

#![cfg(not(target_arch = "wasm32"))]

use std::hint::black_box;

use refmd_nvim_worker::plan_ring_read;
use refmd_nvim_worker::vfs::Vfs;
use refmd_perf_support::{MetricSpec, emit_durations, json, repo_root, time};

#[test]
#[ignore = "perf measurement"]
fn nvim_worker_vfs_and_ring_bench() {
    let tar_path = repo_root().join("priv/static/nvim/nvim-runtime-min.tar.gz");
    assert!(
        tar_path.exists(),
        "Neovim runtime tarball missing at {}",
        tar_path.display()
    );
    let tar_bytes = std::fs::read(&tar_path).unwrap();

    // 1. VFS tar.gz unpack (browser worker cold-boot runtime extraction)
    for _ in 0..2 {
        let mut vfs = Vfs::new();
        vfs.unpack_tar_gz(&tar_bytes).unwrap();
        black_box(&vfs);
    }
    let mut unpack_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        let (_, took) = time(|| {
            let mut vfs = Vfs::new();
            vfs.unpack_tar_gz(black_box(&tar_bytes)).unwrap();
            assert!(vfs.is_dir("runtime"));
            black_box(vfs);
        });
        unpack_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "nvim-worker",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "nvim_worker.vfs_unpack_runtime",
            label: "refmd_nvim_worker::vfs::Vfs::unpack_tar_gz(nvim-runtime-min.tar.gz)",
            target: None,
            meta: json!({"bytes": tar_bytes.len()}),
        },
        unpack_samples,
    );

    // 2. Ring-buffer read planning (10,000 wrap-around operations per sample)
    for _ in 0..3 {
        let mut head = 0usize;
        for i in 0..10_000usize {
            let tail = (head + 137 + (i % 64)) % 65_536;
            if let Some(plan) = plan_ring_read(65_536, head, tail, 256) {
                head = plan.new_head;
            }
        }
        black_box(head);
    }
    let mut ring_samples = Vec::with_capacity(25);
    for _ in 0..25 {
        let (_, took) = time(|| {
            let mut head = 0usize;
            let mut total = 0usize;
            for i in 0..10_000usize {
                let tail = (head + 137 + (i % 64)) % 65_536;
                if let Some(plan) = black_box(plan_ring_read(65_536, head, tail, 256)) {
                    head = plan.new_head;
                    total += plan.total();
                }
            }
            assert!(total > 0);
        });
        ring_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "nvim-worker",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "nvim_worker.ring_read_plan_10k",
            label: "refmd_nvim_worker::plan_ring_read (10k wrap-around ops)",
            target: None,
            meta: json!({"batch": 10_000}),
        },
        ring_samples,
    );
}
