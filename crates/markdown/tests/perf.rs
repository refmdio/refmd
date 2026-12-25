#![cfg(not(target_arch = "wasm32"))]

//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-markdown`:
//! frontmatter parsing & metadata extraction on 100 KiB Markdown documents.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-markdown --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

use std::hint::black_box;

use refmd_perf_support::{MetricSpec, emit_durations, json, large_markdown_doc, time};

#[test]
#[ignore = "perf measurement"]
fn markdown_frontmatter_benchmarks() {
    let doc_100k = large_markdown_doc(100 * 1024);

    for _ in 0..5 {
        let _ = black_box(refmd_markdown::front_matter::parse_model(
            &doc_100k,
            &Default::default(),
        ));
    }

    let mut samples = Vec::with_capacity(30);
    for _ in 0..30 {
        let (_, took) = time(|| {
            for _ in 0..10 {
                let parsed = black_box(refmd_markdown::front_matter::parse_model(
                    black_box(&doc_100k),
                    &Default::default(),
                ));
                assert!(matches!(
                    parsed,
                    refmd_markdown::front_matter::ModelResult::Valid(_)
                ));
            }
        });
        samples.push(took / 10);
    }

    emit_durations(
        MetricSpec {
            suite: "markdown",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "markdown.frontmatter_parse_100kib",
            label: "refmd_markdown::front_matter::parse_model(100 KiB, 10x batched)",
            target: None,
            meta: json!({"bytes": doc_100k.len(), "batch": 10}),
        },
        samples,
    );
}
