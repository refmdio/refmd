#![cfg(not(target_arch = "wasm32"))]

//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-model`:
//! Quick Open fuzzy query scoring across 2,000 / 10,000 vault titles and
//! binary `postcard` wire envelope encode+decode across all 4 document
//! equivalence classes and size boundaries (`10 KiB`, `100 KiB`, `1 MiB`).
//!
//! Run with:
//! ```text
//! cargo test -p refmd-model --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

use std::hint::black_box;

use refmd_model::rpc::{Call, Request};
use refmd_model::{decode_wire, encode_wire};
use refmd_perf_support::{
    DOC_SIZE_BOUNDARIES, DocClass, MetricSpec, emit_durations, generate_doc, is_full_mode, json,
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
fn model_fuzzy_benchmarks() {
    let doc_count = if is_full_mode() { 10_000 } else { 2_000 };
    let titles: Vec<String> = (0..doc_count)
        .map(|i| {
            format!(
                "Projects/Quarter-{}/Architecture Design Note {i:05}",
                i % 12
            )
        })
        .collect();
    let query = refmd_model::fuzzy::Query::parse("arch note 042");

    for _ in 0..3 {
        let mut hits = 0usize;
        for t in &titles {
            if query.match_text(t).is_some() {
                hits += 1;
            }
        }
        black_box(hits);
    }

    let mut samples = Vec::with_capacity(25);
    for _ in 0..25 {
        samples.push(
            time(|| {
                let mut hits = 0usize;
                for t in &titles {
                    if black_box(query.match_text(black_box(t))).is_some() {
                        hits += 1;
                    }
                }
                assert!(hits > 0);
            })
            .1,
        );
    }

    emit_durations(
        MetricSpec {
            suite: "model",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "model.quick_open_fuzzy",
            label: "refmd_model::fuzzy::Query::match_text across vault titles",
            target: None,
            meta: json!({"docs": doc_count}),
        },
        samples,
    );
}

#[test]
#[ignore = "perf measurement"]
fn web_api_rpc_serde_bench() {
    let doc_100k = large_markdown_doc(100 * 1024);
    let req = Request {
        id: 42,
        call: Call::SetText {
            workspace: "AAAAAAAAAAAAAAAAAAAAAA".into(),
            resource: "BBBBBBBBBBBBBBBBBBBBBB".into(),
            text: doc_100k.clone(),
        },
    };

    for _ in 0..5 {
        let wire = encode_wire(&req).unwrap();
        let decoded: Request = decode_wire(&wire).unwrap();
        black_box(decoded);
    }

    let mut samples = Vec::with_capacity(40);
    for _ in 0..40 {
        let (_, took) = time(|| {
            let wire = encode_wire(black_box(&req)).unwrap();
            let decoded: Request = decode_wire(black_box(&wire)).unwrap();
            assert_eq!(black_box(decoded.id), 42);
        });
        samples.push(took);
    }

    emit_durations(
        MetricSpec {
            suite: "model",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "web_api.rpc_request_serde_100kib",
            label: "refmd_model::rpc::Request postcard encode+decode (100 KiB SetText)",
            target: None,
            meta: json!({"bytes": doc_100k.len()}),
        },
        samples,
    );
}

#[test]
#[ignore = "perf measurement"]
fn model_equivalence_classes_rpc_serde_matrix() {
    for class in DocClass::ALL {
        for target in DOC_SIZE_BOUNDARIES {
            let doc = generate_doc(class, target);
            let doc_len = doc.len();
            let req = Request {
                id: 99,
                call: Call::SetText {
                    workspace: "AAAAAAAAAAAAAAAAAAAAAA".into(),
                    resource: "BBBBBBBBBBBBBBBBBBBBBB".into(),
                    text: doc,
                },
            };
            let iters = if target >= 1024 * 1024 { 10 } else { 25 };

            for _ in 0..3 {
                let wire = encode_wire(&req).unwrap();
                let decoded: Request = decode_wire(&wire).unwrap();
                black_box(decoded);
            }

            let mut samples = Vec::with_capacity(iters);
            for _ in 0..iters {
                let (_, took) = time(|| {
                    let wire = encode_wire(black_box(&req)).unwrap();
                    let decoded: Request = decode_wire(black_box(&wire)).unwrap();
                    assert_eq!(black_box(decoded.id), 99);
                });
                samples.push(took);
            }

            let name = format!("model.rpc_serde_{}_{}", class.as_str(), size_label(target));
            let label = format!(
                "Request postcard encode+decode ({}, {})",
                class.as_str(),
                size_label(target)
            );
            emit_durations(
                MetricSpec {
                    suite: "model",
                    layer: "L1_core",
                    perspective: "component",
                    platform: "shared",
                    scenario: None,
                    name: &name,
                    label: &label,
                    target: None,
                    meta: json!({
                        "doc_class": class.as_str(),
                        "bytes": doc_len,
                    }),
                },
                samples,
            );
        }
    }
}
