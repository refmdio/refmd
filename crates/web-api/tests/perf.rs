//! Layer 1 (`L1_core`) performance benchmarks owned by `refmd-web-api`:
//! Binary `postcard` wire envelope encode+decode on 100 KiB `Call::SetText`
//! RPC payloads.
//!
//! Run with:
//! ```text
//! cargo test -p refmd-web-api --release --test perf -- --ignored --nocapture --test-threads 1
//! ```

#![cfg(not(target_arch = "wasm32"))]

use std::hint::black_box;

use refmd_perf_support::{MetricSpec, emit_durations, json, large_markdown_doc, time};
use refmd_web_api::rpc::{Call, Request};
use refmd_web_api::{decode_wire, encode_wire};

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
            suite: "web-api",
            layer: "L1_core",
            perspective: "component",
            platform: "shared",
            scenario: None,
            name: "web_api.rpc_request_serde_100kib",
            label: "refmd_web_api::rpc::Request postcard encode+decode (100 KiB SetText)",
            target: None,
            meta: json!({"bytes": doc_100k.len()}),
        },
        samples,
    );
}
