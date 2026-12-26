#![cfg(not(target_arch = "wasm32"))]

//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-markdown`:
//! frontmatter parsing & metadata extraction across all 4 document equivalence
//! classes (`prose_ascii`, `dense_gfm_code`, `cjk_multibyte`, `heavy_frontmatter`)
//! and size boundaries (`10 KiB`, `100 KiB`, `1 MiB`).
//!
//! Run with:
//! ```text
//! cargo test -p refmd-markdown --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

use std::hint::black_box;

use refmd_perf_support::{
    DOC_SIZE_BOUNDARIES, DocClass, MetricSpec, emit_durations, generate_doc, json,
    large_markdown_doc, time,
};

fn size_label(target_bytes: usize) -> &'static str {
    match target_bytes {
        10_240 => "10kib",
        102_400 => "100kib",
        1_048_576 => "1mib",
        _ => "custom",
    }
}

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

#[test]
#[ignore = "perf measurement"]
fn markdown_equivalence_classes_matrix() {
    let types = Default::default();
    for class in DocClass::ALL {
        for target in DOC_SIZE_BOUNDARIES {
            let doc = generate_doc(class, target);
            let batch = if target >= 1024 * 1024 { 2 } else { 10 };
            let iters = if target >= 1024 * 1024 { 10 } else { 20 };

            for _ in 0..3 {
                let _ = black_box(refmd_markdown::front_matter::parse_model(&doc, &types));
            }

            let mut samples = Vec::with_capacity(iters);
            for _ in 0..iters {
                let (_, took) = time(|| {
                    for _ in 0..batch {
                        let parsed = black_box(refmd_markdown::front_matter::parse_model(
                            black_box(&doc),
                            &types,
                        ));
                        match class {
                            DocClass::HeavyFrontmatter => assert!(matches!(
                                parsed,
                                refmd_markdown::front_matter::ModelResult::Valid(_)
                            )),
                            _ => assert!(matches!(
                                parsed,
                                refmd_markdown::front_matter::ModelResult::None
                            )),
                        }
                    }
                });
                samples.push(took / batch);
            }

            let name = format!(
                "markdown.frontmatter_{}_{}",
                class.as_str(),
                size_label(target)
            );
            let label = format!(
                "front_matter::parse_model({}, {}, {batch}x batched)",
                class.as_str(),
                size_label(target)
            );
            emit_durations(
                MetricSpec {
                    suite: "markdown",
                    layer: "L1_core",
                    perspective: "component",
                    platform: "shared",
                    scenario: None,
                    name: &name,
                    label: &label,
                    target: None,
                    meta: json!({
                        "doc_class": class.as_str(),
                        "bytes": doc.len(),
                        "batch": batch,
                    }),
                },
                samples,
            );
        }
    }
}
