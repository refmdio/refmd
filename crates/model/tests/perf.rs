#![cfg(not(target_arch = "wasm32"))]

//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-model`:
//! Quick Open fuzzy query scoring across 2,000 / 10,000 vault titles.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-model --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

use std::hint::black_box;

use refmd_perf_support::{MetricSpec, emit_durations, is_full_mode, json, time};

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
