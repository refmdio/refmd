#![cfg(not(target_arch = "wasm32"))]

//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-git-sync`:
//! packfile write/read (200 docs) and 80 KiB Markdown three-way merge.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-git-sync --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

use std::hint::black_box;

use refmd_git_sync::object::{Kind, Object};
use refmd_git_sync::{merge, pack};
use refmd_perf_support::{MetricSpec, emit_durations, json, large_markdown_doc, time};

#[test]
#[ignore = "perf measurement"]
fn git_sync_benchmarks() {
    let doc_count = 200usize;
    let objects: Vec<Object> = (0..doc_count)
        .map(|i| {
            let body = format!(
                "# Note {i:04}\n\nEncrypted collaborative Markdown document {i} for git-sync packfile codec benchmark.\n"
            );
            Object::new(Kind::Blob, body.into_bytes())
        })
        .collect();

    // 1. Packfile write (200 docs)
    let mut sample_pack = Vec::new();
    for _ in 0..2 {
        sample_pack = black_box(pack::write(&objects));
    }
    let mut write_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (p, took) = time(|| black_box(pack::write(&objects)));
        assert!(!p.is_empty());
        sample_pack = p;
        write_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "git-sync",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "git_sync.pack_write_200docs",
            label: "refmd_git_sync::pack::write (200 Markdown blobs)",
            target: None,
            meta: json!({"docs": doc_count, "bytes": sample_pack.len()}),
        },
        write_samples,
    );

    // 2. Packfile read (200 docs)
    for _ in 0..2 {
        let store = black_box(pack::read(&sample_pack).unwrap());
        assert_eq!(store.len(), doc_count);
    }
    let mut read_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (store, took) = time(|| black_box(pack::read(&sample_pack).unwrap()));
        assert_eq!(store.len(), doc_count);
        read_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "git-sync",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "git_sync.pack_read_200docs",
            label: "refmd_git_sync::pack::read (200 Markdown blobs)",
            target: None,
            meta: json!({"docs": doc_count, "bytes": sample_pack.len()}),
        },
        read_samples,
    );

    // 3. Three-way merge on 80 KiB Markdown doc
    let base = large_markdown_doc(80 * 1024);
    let local = format!("{base}\n## Local Edit\nAdded local paragraph.\n");
    let remote = format!("# Remote Heading\n\n{base}");
    for _ in 0..2 {
        let _ = black_box(merge::merge(&base, &local, &remote));
    }
    let mut merge_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (res, took) = time(|| black_box(merge::merge(&base, &local, &remote)));
        assert!(res.text.len() >= base.len());
        merge_samples.push(took);
    }
    emit_durations(
        MetricSpec {
            suite: "git-sync",
            layer: "L1_core",
            perspective: "component",
            platform: "native",
            scenario: None,
            name: "git_sync.three_way_merge_80kib",
            label: "refmd_git_sync::merge::merge (80 KiB Markdown 3-way merge)",
            target: None,
            meta: json!({"bytes": base.len()}),
        },
        merge_samples,
    );
}
