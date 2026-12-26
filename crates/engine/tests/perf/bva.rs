//! Architectural Boundary Value Analysis (BVA) cliff benchmarks and 4-class
//! document equivalence-class benchmarks for `refmd-engine`.
//!
//! Benchmarks both sides of real engine architectural thresholds:
//! 1. `HOT_DOC_CACHE_CAP` (`4` vs `5` working-set documents)
//! 2. `COMPACT_UPDATES` (`127` vs `128` incremental updates)
//! 3. `SEARCH_INDEX_BYTE_BUDGET` (`0` dirty docs vs `>= 128 KiB` dirty docs)
//! 4. 4 Document Equivalence Classes × `[10 KiB, 100 KiB, 1 MiB]`

use std::hint::black_box;

use refmd_perf_support::{DOC_SIZE_BOUNDARIES, DocClass, generate_doc};

use super::*;

fn size_label(target_bytes: usize) -> &'static str {
    match target_bytes {
        10_240 => "10kib",
        102_400 => "100kib",
        1_048_576 => "1mib",
        _ => "custom",
    }
}

/// BVA cliff 1: `HOT_DOC_CACHE_CAP = 4` (working set 4 vs 5 documents of 100 KiB).
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn bva_hot_doc_cache_cap_cliff() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("hot_cache.db");
    let mut server = LocalServer::default();
    let (mut alice, _, _) = person(&mut server, &db_path);
    let ws = alice.create_workspace("HotCacheBVA", now()).unwrap();
    server.sync(&mut alice).unwrap();

    let body = generate_doc(DocClass::DenseGfmCode, 100 * 1024);
    let mut docs = Vec::with_capacity(5);
    for i in 0..5 {
        let doc = alice
            .create_document(ws, &format!("HotDoc {i}"), KIND_MARKDOWN, None, now())
            .unwrap();
        alice
            .set_document_text(ws, doc, &format!("{body}\n<!-- id={i} -->\n"), now())
            .unwrap();
        docs.push(doc);
    }
    server.sync(&mut alice).unwrap();

    // Prime the 4-doc working set (<= HOT_DOC_CACHE_CAP: 100% RAM cache hit).
    for &doc in &docs[..4] {
        black_box(alice.document_text(ws, doc).unwrap());
    }
    let mut samples_4 = Vec::with_capacity(40);
    for i in 0..40 {
        let doc = docs[i % 4];
        let (_, took) = time(|| {
            let text = black_box(alice.document_text(ws, doc).unwrap());
            assert!(text.len() >= 100 * 1024);
        });
        samples_4.push(took);
    }

    // Now cycle across 5 docs (HOT_DOC_CACHE_CAP + 1: every access evicts LRU
    // and forces SQLCipher + Loro snapshot reload).
    for &doc in &docs {
        black_box(alice.document_text(ws, doc).unwrap());
    }
    let mut samples_5 = Vec::with_capacity(40);
    for i in 0..40 {
        let doc = docs[i % 5];
        let (_, took) = time(|| {
            let text = black_box(alice.document_text(ws, doc).unwrap());
            assert!(text.len() >= 100 * 1024);
        });
        samples_5.push(took);
    }

    let p50_4 = emit_metric(
        "engine.bva_hot_cache_4_docs",
        "Engine::document_text() round-robin 4x100KiB docs (<= HOT_DOC_CACHE_CAP)",
        samples_4,
        None,
        serde_json::json!({"working_set": 4, "cache_cap": 4, "bytes": body.len()}),
    );
    let p50_5 = emit_metric(
        "engine.bva_hot_cache_5_docs",
        "Engine::document_text() round-robin 5x100KiB docs (HOT_DOC_CACHE_CAP + 1 thrash)",
        samples_5,
        None,
        serde_json::json!({"working_set": 5, "cache_cap": 4, "bytes": body.len()}),
    );
    let ratio = if p50_4 > 0.0 { p50_5 / p50_4 } else { 1.0 };
    emit_scalar(
        "engine.bva_hot_cache_cliff_ratio",
        "HOT_DOC_CACHE_CAP cliff ratio: p50(5 docs) / p50(4 docs)",
        "ratio",
        ratio,
        None,
        serde_json::json!({
            "p50_4_ms": (p50_4 * 1000.0).round() / 1000.0,
            "p50_5_ms": (p50_5 * 1000.0).round() / 1000.0,
            "scaling_ratio": (ratio * 100.0).round() / 100.0,
        }),
    );
}

/// BVA cliff 2: `COMPACT_UPDATES = 128` (`127` vs `128` incremental updates).
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn bva_compact_updates_cliff() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("compact_bva.db");
    let mut server = LocalServer::default();
    let (mut alice, _, key) = person(&mut server, &db_path);
    let ws = alice.create_workspace("CompactBVA", now()).unwrap();
    server.sync(&mut alice).unwrap();

    let base_body = generate_doc(DocClass::ProseAscii, 20 * 1024);
    let trials = if is_full_mode() { 10 } else { 5 };

    let mut edit_127_samples = Vec::with_capacity(trials);
    let mut edit_128_samples = Vec::with_capacity(trials);
    let mut open_127_samples = Vec::with_capacity(trials);
    let mut open_128_samples = Vec::with_capacity(trials);

    for t in 0..trials {
        let doc = alice
            .create_document(ws, &format!("CompactDoc {t}"), KIND_MARKDOWN, None, now())
            .unwrap();
        alice.set_document_text(ws, doc, &base_body, now()).unwrap();

        // Apply 126 incremental edits (stored.updates = 126).
        for i in 0..126 {
            alice
                .edit_document(ws, doc, now(), |d| {
                    d.body()
                        .insert(i % 200, "a")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        }

        // 127th incremental edit (stored.updates = 127, just below COMPACT_UPDATES=128).
        let (_, took_127) = time(|| {
            alice
                .edit_document(ws, doc, now(), |d| {
                    d.body()
                        .insert(0, "b")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        });
        edit_127_samples.push(took_127);

        // Cold open with 127 uncompacted incremental updates on disk.
        drop(alice);
        let cold_127 = open_engine(&db_path, &key);
        let (_, open_127) = time(|| {
            let text = black_box(cold_127.document_text(ws, doc).unwrap());
            assert!(text.len() > base_body.len());
        });
        open_127_samples.push(open_127);
        alice = cold_127;

        // 128th incremental edit (stored.updates + 1 == COMPACT_UPDATES -> triggers snapshot compaction).
        let (_, took_128) = time(|| {
            alice
                .edit_document(ws, doc, now(), |d| {
                    d.body()
                        .insert(0, "c")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        });
        edit_128_samples.push(took_128);

        // Cold open immediately after snapshot compaction at 128 updates.
        drop(alice);
        let cold_128 = open_engine(&db_path, &key);
        let (_, open_128) = time(|| {
            let text = black_box(cold_128.document_text(ws, doc).unwrap());
            assert!(text.len() > base_body.len());
        });
        open_128_samples.push(open_128);
        alice = cold_128;
    }

    emit_metric(
        "engine.bva_compact_127_edit",
        "Engine::edit_document() at 127th update (below COMPACT_UPDATES=128)",
        edit_127_samples,
        None,
        serde_json::json!({"updates": 127, "compact_threshold": 128}),
    );
    emit_metric(
        "engine.bva_compact_128_edit",
        "Engine::edit_document() at 128th update (triggers COMPACT_UPDATES=128)",
        edit_128_samples,
        None,
        serde_json::json!({"updates": 128, "compact_threshold": 128}),
    );
    emit_metric(
        "engine.bva_compact_127_cold_open",
        "Cold Engine::document_text() replaying 127 uncompacted updates",
        open_127_samples,
        None,
        serde_json::json!({"updates": 127, "compact_threshold": 128}),
    );
    emit_metric(
        "engine.bva_compact_128_cold_open",
        "Cold Engine::document_text() loading freshly compacted 128-update snapshot",
        open_128_samples,
        None,
        serde_json::json!({"updates": 128, "compact_threshold": 128}),
    );
}

/// BVA cliff 3: `SEARCH_INDEX_BYTE_BUDGET = 128 KiB` dirty-doc FTS refresh cliff.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn bva_search_index_byte_budget_cliff() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("search_budget_bva.db");
    let mut server = LocalServer::default();
    let (mut alice, _, _) = person(&mut server, &db_path);
    let ws = alice.create_workspace("SearchBudgetBVA", now()).unwrap();
    server.sync(&mut alice).unwrap();

    // Seed 50 baseline docs and fully index them.
    let small_body = generate_doc(DocClass::ProseAscii, 4 * 1024);
    for i in 0..50 {
        let d = alice
            .create_document(ws, &format!("BaseNote {i}"), KIND_MARKDOWN, None, now())
            .unwrap();
        alice.set_document_text(ws, d, &small_body, now()).unwrap();
    }
    let _ = alice.index_documents().unwrap();

    // Clean search: 0 dirty docs.
    for _ in 0..3 {
        black_box(alice.search("encryption audit").unwrap());
    }
    let mut clean_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time(|| {
            let hits = black_box(alice.search("encryption audit").unwrap());
            assert!(!hits.is_empty());
        });
        clean_samples.push(took);
    }

    // Dirty search at SEARCH_INDEX_BYTE_BUDGET (128 KiB): dirty 4 docs x 36 KiB = 144 KiB
    // before each search so `search_in` pays incremental FTS re-indexing up to budget.
    let dirty_body = generate_doc(DocClass::CjkMultibyte, 36 * 1024);
    let mut dirty_docs = Vec::with_capacity(4);
    for i in 0..4 {
        let d = alice
            .create_document(ws, &format!("DirtyDoc {i}"), KIND_MARKDOWN, None, now())
            .unwrap();
        alice.set_document_text(ws, d, &dirty_body, now()).unwrap();
        dirty_docs.push(d);
    }
    let _ = alice.index_documents().unwrap();

    let mut dirty_samples = Vec::with_capacity(10);
    for round in 0..10 {
        for (idx, &doc) in dirty_docs.iter().enumerate() {
            alice
                .edit_document(ws, doc, now(), |d| {
                    d.body()
                        .insert(0, &format!("<!-- dirty-{round}-{idx} -->\n"))
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        }
        let (_, took) = time(|| {
            let hits = black_box(alice.search("暗号化検索テスト").unwrap());
            assert!(!hits.is_empty());
        });
        dirty_samples.push(took);
        // Drain any remainder so the next round starts cleanly.
        let _ = alice.index_documents().unwrap();
    }

    let p50_clean = emit_metric(
        "engine.bva_search_0_dirty",
        "Engine::search() with 0 dirty docs (clean FTS5 index)",
        clean_samples,
        None,
        serde_json::json!({"dirty_docs": 0, "byte_budget": 131_072}),
    );
    let p50_dirty = emit_metric(
        "engine.bva_search_budget_dirty",
        "Engine::search() with >=128 KiB dirty docs (SEARCH_INDEX_BYTE_BUDGET refresh)",
        dirty_samples,
        None,
        serde_json::json!({"dirty_docs": dirty_docs.len(), "byte_budget": 131_072}),
    );
    let ratio = if p50_clean > 0.0 {
        p50_dirty / p50_clean
    } else {
        1.0
    };
    emit_scalar(
        "engine.bva_search_dirty_cliff_ratio",
        "SEARCH_INDEX_BYTE_BUDGET cliff ratio: p50(budget dirty) / p50(0 dirty)",
        "ratio",
        ratio,
        None,
        serde_json::json!({
            "p50_clean_ms": (p50_clean * 1000.0).round() / 1000.0,
            "p50_dirty_ms": (p50_dirty * 1000.0).round() / 1000.0,
            "scaling_ratio": (ratio * 100.0).round() / 100.0,
        }),
    );
}

/// Document equivalence classes × size boundaries `[10 KiB, 100 KiB, 1 MiB]`
/// through `Engine::set_document_text` + `Engine::document_text`.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn bva_document_equivalence_classes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("doc_classes.db");
    let mut server = LocalServer::default();
    let (mut alice, _, _) = person(&mut server, &db_path);
    let ws = alice.create_workspace("DocClasses", now()).unwrap();
    server.sync(&mut alice).unwrap();

    for class in DocClass::ALL {
        for target in DOC_SIZE_BOUNDARIES {
            let body = generate_doc(class, target);
            let doc_len = body.len();
            let doc = alice
                .create_document(
                    ws,
                    &format!("EqClass {} {}", class.as_str(), size_label(target)),
                    KIND_MARKDOWN,
                    None,
                    now(),
                )
                .unwrap();
            alice.set_document_text(ws, doc, &body, now()).unwrap();
            server.sync(&mut alice).unwrap();

            // Warmup + measure read
            for _ in 0..2 {
                let text = black_box(alice.document_text(ws, doc).unwrap());
                assert_eq!(text.len(), doc_len);
            }
            let iters = if target >= 1024 * 1024 { 10 } else { 20 };
            let mut samples = Vec::with_capacity(iters);
            for _ in 0..iters {
                let (_, took) = time(|| {
                    let text = black_box(alice.document_text(ws, doc).unwrap());
                    assert_eq!(text.len(), doc_len);
                });
                samples.push(took);
            }

            let name = format!(
                "engine.doc_class_read_{}_{}",
                class.as_str(),
                size_label(target)
            );
            let label = format!(
                "Engine::document_text({}, {})",
                class.as_str(),
                size_label(target)
            );
            emit_metric(
                &name,
                &label,
                samples,
                None,
                serde_json::json!({
                    "doc_class": class.as_str(),
                    "bytes": doc_len,
                }),
            );
        }
    }
}
