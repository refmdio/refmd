//! Pure-Rust WebAssembly + OPFS SQLCipher performance benchmarks running inside
//! a real browser Dedicated Worker via `wasm-bindgen-test-runner`.
//!
//! Matches the Native L1 parity scenarios in `crates/engine/tests/perf/main.rs`
//! (identical warmups, batching, and linear-interpolated quantiles).
//!
//! Run via:
//! ```text
//! mix refmd.perf run --suite web-wasm --save wasm-check
//! ```

#![cfg(target_arch = "wasm32")]

use std::hint::black_box;
use std::path::PathBuf;

use refmd_engine::Engine;
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::web::opfs;
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_dedicated_worker);

fn now_ms() -> f64 {
    if let Ok(perf) = js_sys::Reflect::get(&js_sys::global(), &"performance".into())
        && let Ok(now_fn) = js_sys::Reflect::get(&perf, &"now".into())
        && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(now_fn)
        && let Ok(val) = func.call0(&perf)
        && let Some(ms) = val.as_f64()
    {
        return ms;
    }
    js_sys::Date::now()
}

fn time_ms<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t0 = now_ms();
    let v = f();
    (v, (now_ms() - t0).max(0.0))
}

fn emit_wasm_metric(
    name: &str,
    label: &str,
    scenario: Option<&str>,
    vals: Vec<f64>,
    target_ms: Option<f64>,
    meta: serde_json::Value,
) {
    let spec = refmd_perf_support::MetricSpec {
        suite: "web-wasm",
        layer: "L1_core",
        perspective: "component",
        platform: "wasm",
        scenario,
        name,
        label,
        target: target_ms,
        meta,
    };
    let (record, _, _, _, _) = refmd_perf_support::build_samples_record(&spec, vals);
    console_log!("[perf-json] {record}");
}

#[wasm_bindgen_test]
async fn web_wasm_opfs_engine_benchmarks() {
    let t_boot = now_ms();
    opfs::install().await.unwrap();
    opfs::reserve(8).await.unwrap();
    let opfs_init_ms = (now_ms() - t_boot).max(0.0);
    emit_wasm_metric(
        "web.opfs_install",
        "Browser OPFS SAHPool install + reserve(8)",
        None,
        vec![opfs_init_ms],
        None,
        serde_json::json!({}),
    );

    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand).unwrap();
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();

    // 1. create_account_pqc: 1 warmup + 5 fresh OPFS DBs (matching Native n=5).
    {
        let mut w_eng = Engine::open(
            Store::open(
                &PathBuf::from(format!("/perf-w-{suffix}.db")),
                &DatabaseKey::generate().unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let _ = black_box(w_eng.create_account(1_700_000_000_000).unwrap());
    }
    let mut create_acct_samples = Vec::with_capacity(5);
    for k in 0..5 {
        let db_k = PathBuf::from(format!("/perf-a-{suffix}-{k}.db"));
        let mut eng_k =
            Engine::open(Store::open(&db_k, &DatabaseKey::generate().unwrap()).unwrap()).unwrap();
        let (_, took) = time_ms(|| eng_k.create_account(1_700_000_000_000).unwrap());
        create_acct_samples.push(took);
    }
    emit_wasm_metric(
        "web.wasm_create_account_pqc",
        "WASM ML-DSA-87 + ML-KEM-1024 create_account + OPFS commit",
        Some("create_account_pqc"),
        create_acct_samples,
        None,
        serde_json::json!({"journal_mode": "opfs_rollback"}),
    );

    let db_path = PathBuf::from(format!("/perf-main-{suffix}.db"));
    let key = DatabaseKey::generate().unwrap();
    let mut engine = Engine::open(Store::open(&db_path, &key).unwrap()).unwrap();
    engine.create_account(1_700_000_000_000).unwrap();

    // 2. OPFS SQLCipher FTS5 insert: 3 warmup batches + 20 timed batches (matching Native).
    for batch in 0..23 {
        let (_, _) = time_ms(|| {
            engine
                .store_mut()
                .transaction(|tx| -> Result<(), refmd_engine::Error> {
                    for i in 0..10 {
                        let idx = batch * 10 + i;
                        let body = format!(
                            "# OPFS Note {idx}\n\nEncrypted collaborative Markdown document {idx} with quarterly encryption audit.\n"
                        );
                        tx.execute(
                            "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, '', ?3, ?4)",
                            rusqlite::params![
                                format!("OPFS Note {idx}"),
                                body,
                                vec![1u8; 16],
                                (idx as u128).to_le_bytes().to_vec()
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        });
    }
    let mut insert_samples = Vec::with_capacity(20);
    for batch in 23..43 {
        let (_, took) = time_ms(|| {
            engine
                .store_mut()
                .transaction(|tx| -> Result<(), refmd_engine::Error> {
                    for i in 0..10 {
                        let idx = batch * 10 + i;
                        let body = format!(
                            "# OPFS Note {idx}\n\nEncrypted collaborative Markdown document {idx} with quarterly encryption audit.\n"
                        );
                        tx.execute(
                            "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, '', ?3, ?4)",
                            rusqlite::params![
                                format!("OPFS Note {idx}"),
                                body,
                                vec![1u8; 16],
                                (idx as u128).to_le_bytes().to_vec()
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        });
        insert_samples.push(took);
    }
    emit_wasm_metric(
        "web.opfs_fts_insert_10docs",
        "WASM OPFS SQLCipher transaction inserting 10 FTS5 docs",
        Some("fts_insert_10docs"),
        insert_samples,
        None,
        serde_json::json!({"docs": 200, "journal_mode": "opfs_rollback"}),
    );

    // 3. FTS5 search: 5 warmup + 20 samples of 10 batched queries (avoids sub-ms timer quantization).
    for _ in 0..5 {
        black_box(
            refmd_engine::document::search(engine.store().connection(), "encryption audit")
                .unwrap(),
        );
    }
    let mut search_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time_ms(|| {
            for _ in 0..10 {
                let hits = black_box(
                    refmd_engine::document::search(engine.store().connection(), "encryption audit")
                        .unwrap(),
                );
                assert!(!hits.is_empty());
            }
        });
        search_samples.push(took / 10.0);
    }
    emit_wasm_metric(
        "web.opfs_fts_search_200docs",
        "WASM OPFS SQLCipher FTS5 trigram search (per-query, 10x batched)",
        Some("fts_search_200docs"),
        search_samples,
        None,
        serde_json::json!({"docs": 200, "batch": 10, "journal_mode": "opfs_rollback"}),
    );

    // 4. device_scope: 5 warmup + 20 samples of 10 batched calls.
    for _ in 0..5 {
        let _ = black_box(engine.device_scope());
    }
    let mut acct_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time_ms(|| {
            for _ in 0..10 {
                let _ = black_box(engine.device_scope());
            }
        });
        acct_samples.push(took / 10.0);
    }
    emit_wasm_metric(
        "web.wasm_device_scope_pqc",
        "WASM Engine::device_scope() (per-call, 10x batched)",
        Some("device_scope_pqc"),
        acct_samples,
        None,
        serde_json::json!({"batch": 10}),
    );

    drop(engine);
    let _ = KIND_MARKDOWN;
}
