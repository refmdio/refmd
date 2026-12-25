use std::hint::black_box;
use std::sync::{Arc, Mutex};

use base64ct::{Base64, Encoding as _};
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::plugin_host::document_id;
use refmd_plugins::capability::{Capability, Grants};
use refmd_plugins::native::{Instance, Runtime};
use serde_json::{Value, json};

use super::{
    PLUGIN_TIME_LIMIT, activate_instance, make_services, open_disk_engine, render_view_response,
};
use crate::perf::bench::{emit_metric, is_full_mode, large_markdown_doc, load_official_wasm, time};
use crate::shared::ItemId;
use crate::shared::plugins::template::Templates;

#[test]
#[ignore = "perf measurement"]
fn plugins_slides_cold_start_and_50_keystroke_bench() {
    let Some(wasm) = load_official_wasm("org.refmd.slides", "refmd_plugin_slides") else {
        println!("WARN: org.refmd.slides .wasm not found; skipping slides benchmark");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let (eng, mut server, ws) = open_disk_engine(dir.path(), "slides.db");
    let empty_grants = Grants::default();

    let eng_arc = Arc::new(Mutex::new(eng));
    let cache_dir = dir.path().join("wasmtime-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cached_runtime = Runtime::with_cache(Some(&cache_dir)).expect("cached runtime");
    let loaded = cached_runtime.load(&wasm).expect("load slides");

    let templates = Templates::new(&loaded.manifest.templates, &loaded.manifest.messages);

    // 2. 50-slide Markdown deck keystroke (WASM + template fill + HTML parse portion)
    let mut deck = String::from("---\nmarp: true\ntheme: default\npaginate: true\n---\n\n");
    for s in 1..=50 {
        deck.push_str(&format!(
            "# Slide {s}: Architecture Overview\n\n- Key point A for slide {s}\n- Key point B with **emphasis** and `inline_code`\n- Key point C discussing encrypted CRDT sync\n\n<!--\nSpeaker notes for slide {s}.\n-->\n\n---\n\n"
        ));
    }

    let doc = {
        let mut e = eng_arc.lock().unwrap();
        let doc = e
            .create_document(ws, "Deck", KIND_MARKDOWN, None, 3)
            .unwrap();
        e.set_document_text(ws, doc, &deck, 3).unwrap();
        server.sync(&mut e).unwrap();
        doc
    };
    let doc_tok = document_id(ws, doc);
    let svc = make_services(
        &eng_arc,
        ws,
        "org.refmd.slides",
        vec![],
        &empty_grants,
        Some(doc_tok.clone()),
    );
    let mut inst = Instance::new(&cached_runtime, &loaded, empty_grants.clone(), svc).unwrap();
    activate_instance(&mut inst, &empty_grants);
    let open_resp = inst
        .request(
            "view.open",
            json!({
                "instance": "perf-slides",
                "view": "marp",
                "document": doc_tok,
                "text": deck,
                "selection": { "start": 100, "end": 100 }
            }),
            vec![doc_tok.clone()],
            PLUGIN_TIME_LIMIT,
        )
        .unwrap();
    let _ = render_view_response(&templates, &open_resp);

    // Warmup 3 iterations
    let insert_at = deck.len() / 2;
    for _ in 0..3 {
        let mut edited = deck.clone();
        edited.insert_str(insert_at, " warm");
        let r = inst
            .request(
                "view.text",
                json!({
                    "instance": "perf-slides",
                    "document": doc_tok,
                    "text": edited,
                    "selection": { "start": insert_at, "end": insert_at }
                }),
                vec![doc_tok.clone()],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        black_box(render_view_response(&templates, &r));
    }

    let mut samples = Vec::with_capacity(25);
    for i in 0..25 {
        let mut edited = deck.clone();
        edited.insert_str(insert_at, &format!(" key{i:02}"));
        let (_, took) = time(|| {
            let resp = inst
                .request(
                    "view.text",
                    json!({
                        "instance": "perf-slides",
                        "document": doc_tok,
                        "text": edited,
                        "selection": { "start": insert_at, "end": insert_at }
                    }),
                    vec![doc_tok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            let nodes = black_box(render_view_response(&templates, &resp));
            assert!(nodes > 0);
        });
        samples.push(took);
    }
    emit_metric(
        "plugins",
        "plugins.slides_50_keystroke",
        "50-slide deck view.text + template fill + HTML parse (excl. GPUI paint)",
        samples,
        Some(200.0),
        json!({"slides": 50, "deck_bytes": deck.len()}),
    );
}

#[test]
#[ignore = "perf measurement"]
fn plugins_journal_canvas_bases_bench() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("wasmtime-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let runtime = Runtime::with_cache(Some(&cache_dir)).expect("wasmtime runtime");
    let full = is_full_mode();

    // ---- Journal (on-disk SQLCipher, warmup, fixed query) ----
    if let Some(wasm) = load_official_wasm("org.refmd.journal", "refmd_plugin_journal") {
        let loaded = runtime.load(&wasm).expect("load journal");
        let templates = Templates::new(&loaded.manifest.templates, &loaded.manifest.messages);
        let (mut eng, mut server, ws) = open_disk_engine(dir.path(), "journal.db");

        let entry_count = if full { 400 } else { 200 };
        let mut journal_md = String::with_capacity(entry_count * 250);
        for d in 0..entry_count {
            let month = (d / 28) % 12 + 1;
            let day = (d % 28) + 1;
            let year = 2025 + (d / 336);
            journal_md.push_str(&format!(
                "## {year:04}-{month:02}-{day:02}\n\n### 09:30 Morning standup #{d}\nWorked on sync engine performance and encryption audit #perf #daily.\n\n### 15:00 Design notes\nReviewed plugin host calls and caching strategy #design.\n\n"
            ));
        }
        let jdoc = eng
            .create_document(ws, "Work Journal", "org.refmd.journal.journal", None, 3)
            .unwrap();
        eng.set_document_text(ws, jdoc, &journal_md, 3).unwrap();
        server.sync(&mut eng).unwrap();
        let jtok = document_id(ws, jdoc);
        let ws_tok = ItemId::from(ws).encode();
        let eng = Arc::new(Mutex::new(eng));
        let mut grants = Grants::default();
        grants.0.insert(Capability::ReadDocuments);
        grants.0.insert(Capability::WriteDocuments);
        let svc = make_services(
            &eng,
            ws,
            "org.refmd.journal",
            vec!["org.refmd.journal.journal".into()],
            &grants,
            Some(jtok.clone()),
        );
        let mut inst = Instance::new(&runtime, &loaded, grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &grants);
        let open_resp = inst
            .request(
                "view.open",
                json!({
                    "instance": "perf-journal",
                    "view": "journal",
                    "workspace": ws_tok,
                    "document": jtok,
                    "editable": true,
                    "language": "en"
                }),
                vec![jtok.clone()],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        black_box(render_view_response(&templates, &open_resp));

        // Warmup 3x + 20 fixed-query samples
        for _ in 0..3 {
            let r = inst
                .request(
                    "view.event",
                    json!({
                        "instance": "perf-journal",
                        "view": "journal",
                        "workspace": ws_tok,
                        "document": jtok,
                        "event": { "target": "search", "type": "input", "value": "perf" }
                    }),
                    vec![jtok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            black_box(render_view_response(&templates, &r));
        }
        let mut samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.event",
                        json!({
                            "instance": "perf-journal",
                            "view": "journal",
                            "workspace": ws_tok,
                            "document": jtok,
                            "event": { "target": "search", "type": "input", "value": "perf" }
                        }),
                        vec![jtok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.journal_search_event",
            "Journal search input event + full template render (on-disk DB)",
            samples,
            None,
            json!({"days": entry_count, "bytes": journal_md.len()}),
        );
    } else {
        println!("WARN: org.refmd.journal .wasm not found; skipping journal benchmark");
    }

    // ---- Canvas: 50/100-node pointermove pan (on-disk SQLCipher, warmup) ----
    if let Some(wasm) = load_official_wasm("org.refmd.canvas", "refmd_plugin_canvas") {
        let loaded = runtime.load(&wasm).expect("load canvas");
        let templates = Templates::new(&loaded.manifest.templates, &loaded.manifest.messages);
        let (mut eng, mut server, ws) = open_disk_engine(dir.path(), "canvas.db");

        let node_count = if full { 100 } else { 50 };
        let nodes: Vec<Value> = (0..node_count)
            .map(|i| {
                json!({
                    "id": format!("n{i}"),
                    "type": "text",
                    "text": format!("# Card {i}\nNotes for node {i}"),
                    "x": ((i % 10) * 260) as f64,
                    "y": ((i / 10) * 180) as f64,
                    "width": 220.0,
                    "height": 120.0
                })
            })
            .collect();
        let edges: Vec<Value> = (0..(node_count - 1))
            .map(|i| {
                json!({
                    "id": format!("e{i}"),
                    "fromNode": format!("n{i}"),
                    "fromSide": "right",
                    "toNode": format!("n{}", i + 1),
                    "toSide": "left"
                })
            })
            .collect();
        let board_json = json!({ "nodes": nodes, "edges": edges }).to_string();

        let cdoc = eng
            .create_document(ws, "Board", "org.refmd.canvas.canvas", None, 3)
            .unwrap();
        eng.set_document_text(ws, cdoc, &board_json, 3).unwrap();
        server.sync(&mut eng).unwrap();
        let ctok = document_id(ws, cdoc);
        let ws_tok = ItemId::from(ws).encode();
        let eng = Arc::new(Mutex::new(eng));
        let mut grants = Grants::default();
        grants.0.insert(Capability::ReadDocuments);
        grants.0.insert(Capability::WriteDocuments);
        let svc = make_services(
            &eng,
            ws,
            "org.refmd.canvas",
            vec!["org.refmd.canvas.canvas".into()],
            &grants,
            Some(ctok.clone()),
        );
        let mut inst = Instance::new(&runtime, &loaded, grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &grants);
        let open_resp = inst
            .request(
                "view.open",
                json!({
                    "instance": "perf-canvas",
                    "view": "canvas",
                    "workspace": ws_tok,
                    "document": ctok,
                    "editable": true,
                    "viewport": { "width": 1280, "height": 800 }
                }),
                vec![ctok.clone()],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        black_box(render_view_response(&templates, &open_resp));

        let _ = inst
            .request(
                "view.event",
                json!({
                    "instance": "perf-canvas",
                    "event": {
                        "target": "stage",
                        "type": "pointerdown",
                        "x": 400.0,
                        "y": 300.0,
                        "button": 1
                    }
                }),
                vec![ctok.clone()],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();

        for i in 0..3 {
            let r = inst
                .request(
                    "view.event",
                    json!({
                        "instance": "perf-canvas",
                        "event": { "target": "stage", "type": "pointermove", "x": 400.0 + i as f64, "y": 300.0 }
                    }),
                    vec![ctok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            black_box(render_view_response(&templates, &r));
        }

        let mut samples = Vec::with_capacity(25);
        for i in 1..=25 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.event",
                        json!({
                            "instance": "perf-canvas",
                            "event": {
                                "target": "stage",
                                "type": "pointermove",
                                "x": 405.0 + (i as f64) * 5.0,
                                "y": 300.0 + (i as f64) * 3.0
                            }
                        }),
                        vec![ctok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.canvas_pointermove",
            "Canvas pointermove pan + template render (excl. wait & GPUI paint)",
            samples,
            None,
            json!({"nodes": node_count, "edges": node_count - 1}),
        );
    } else {
        println!("WARN: org.refmd.canvas .wasm not found; skipping canvas benchmark");
    }

    // ---- Bases: on-disk SQLCipher, open + fixed-query search + inline property edit ----
    if let Some(wasm) = load_official_wasm("org.refmd.bases", "refmd_plugin_bases") {
        let loaded = runtime.load(&wasm).expect("load bases");
        let templates = Templates::new(&loaded.manifest.templates, &loaded.manifest.messages);
        let (mut eng, mut server, ws) = open_disk_engine(dir.path(), "bases.db");

        let doc_count = if full { 300 } else { 120 };
        for i in 0..doc_count {
            let d = eng
                .create_document(ws, &format!("Task {i:03}"), KIND_MARKDOWN, None, 3)
                .unwrap();
            let md = format!(
                "---\nstatus: {}\ndone: {}\npriority: {}\nowner: user-{}\n---\n# Task {i:03}\n\nDetails for task {i}.\n",
                if i % 3 == 0 { "done" } else { "open" },
                if i % 3 == 0 { "true" } else { "false" },
                (i % 5) + 1,
                i % 6
            );
            eng.set_document_text(ws, d, &md, 3).unwrap();
        }
        let base_doc = eng
            .create_document(ws, "Tasks Base", "org.refmd.bases.base", None, 3)
            .unwrap();
        let base_yaml = "views:\n  - type: table\n    name: All Tasks\n    order:\n      - file.name\n      - done\n      - status\n      - priority\n      - owner\n";
        eng.set_document_text(ws, base_doc, base_yaml, 3).unwrap();
        server.sync(&mut eng).unwrap();

        let btok = document_id(ws, base_doc);
        let ws_tok = ItemId::from(ws).encode();
        let eng = Arc::new(Mutex::new(eng));
        let mut grants = Grants::default();
        grants.0.insert(Capability::ReadDocuments);
        grants.0.insert(Capability::WriteDocuments);
        let svc = make_services(
            &eng,
            ws,
            "org.refmd.bases",
            vec!["org.refmd.bases.base".into()],
            &grants,
            Some(btok.clone()),
        );
        let mut inst = Instance::new(&runtime, &loaded, grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &grants);

        // Warmup once, then 5 samples of view.open
        let warm = inst
            .request(
                "view.open",
                json!({
                    "instance": "perf-bases",
                    "view": "base",
                    "workspace": ws_tok,
                    "document": btok,
                    "editable": true
                }),
                vec![btok.clone()],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        black_box(render_view_response(&templates, &warm));

        let mut open_samples = Vec::with_capacity(5);
        for _ in 0..5 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.open",
                        json!({
                            "instance": "perf-bases",
                            "view": "base",
                            "workspace": ws_tok,
                            "document": btok,
                            "editable": true
                        }),
                        vec![btok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            open_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.bases_open_query",
            "Bases view.open (on-disk documents.query + template render)",
            open_samples,
            None,
            json!({"docs": doc_count}),
        );

        // Fixed query search (warmup 2x + 15 samples)
        for _ in 0..2 {
            let r = inst
                .request(
                    "view.event",
                    json!({
                        "instance": "perf-bases",
                        "event": { "target": "search", "type": "input", "value": "done" }
                    }),
                    vec![btok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            black_box(render_view_response(&templates, &r));
        }
        let mut search_samples = Vec::with_capacity(15);
        for _ in 0..15 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.event",
                        json!({
                            "instance": "perf-bases",
                            "event": { "target": "search", "type": "input", "value": "done" }
                        }),
                        vec![btok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            search_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.bases_search_event",
            "Bases search keystroke + full template render (fixed query)",
            search_samples,
            None,
            json!({"docs": doc_count}),
        );

        // Inline boolean checkbox edit (triggers write_property -> full workspace re-query today!)
        let mut edit_samples = Vec::with_capacity(5);
        for i in 0..5 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.event",
                        json!({
                            "instance": "perf-bases",
                            "event": { "target": "check:0:1", "type": "change", "value": i % 2 == 0 }
                        }),
                        vec![btok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            edit_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.bases_inline_property_edit",
            "Bases inline checkbox edit (write_property + full re-render)",
            edit_samples,
            None,
            json!({"docs": doc_count}),
        );
    } else {
        println!("WARN: org.refmd.bases .wasm not found; skipping bases benchmark");
    }
}

/// Benchmarks the 4 heaviest official WASM plugins:
/// `mermaid` (~16.7 MiB), `converter` (~11.7 MiB), `pdf` (~4.3 MiB), and
/// `math` (~3.0 MiB).
#[test]
#[ignore = "perf measurement"]
fn plugins_heavy_renderers_converter_and_pdf_bench() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("wasmtime-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let runtime = Runtime::with_cache(Some(&cache_dir)).expect("wasmtime runtime");
    let (mut eng, mut server, ws) = open_disk_engine(dir.path(), "heavy.db");
    let doc = eng
        .create_document(ws, "HostDoc", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut eng).unwrap();
    let doc_tok = document_id(ws, doc);
    let eng_arc = Arc::new(Mutex::new(eng));
    let empty_grants = Grants::default();

    // ---- 1. Mermaid (~16.7 MiB WASM): cold cached load + 20-node flowchart render ----
    if let Some(wasm) = load_official_wasm("org.refmd.mermaid", "refmd_plugin_mermaid") {
        let loaded = runtime.load(&wasm).expect("load mermaid");
        let (_, cold_cached) = time(|| {
            let lp = runtime.load(&wasm).expect("load cached mermaid");
            let svc = make_services(
                &eng_arc,
                ws,
                "org.refmd.mermaid",
                vec![],
                &empty_grants,
                None,
            );
            let mut inst = Instance::new(&runtime, &lp, empty_grants.clone(), svc).unwrap();
            activate_instance(&mut inst, &empty_grants);
        });
        emit_metric(
            "plugins",
            "plugins.mermaid_cold_start_cached",
            "Wasmtime disk-cached load + instantiate (mermaid ~16.7 MiB)",
            vec![cold_cached],
            None,
            json!({"wasm_bytes": wasm.len()}),
        );

        let svc = make_services(
            &eng_arc,
            ws,
            "org.refmd.mermaid",
            vec![],
            &empty_grants,
            None,
        );
        let mut inst = Instance::new(&runtime, &loaded, empty_grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &empty_grants);
        let mut flowchart = String::from("flowchart TD\n");
        for i in 0..20 {
            flowchart.push_str(&format!(
                "  N{i}[Stage {i}: Encrypt] --> N{}[Stage {}: Verify]\n",
                i + 1,
                i + 1
            ));
        }
        // Warmup
        let _ = inst
            .request(
                "render",
                json!({ "language": "mermaid", "source": flowchart, "theme": { "mode": "light" } }),
                vec![],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        let mut samples = Vec::with_capacity(12);
        for _ in 0..12 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "render",
                        json!({ "language": "mermaid", "source": flowchart, "theme": { "mode": "light" } }),
                        vec![],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let svg = resp["svg"].as_str().expect("svg");
                let clean = black_box(refmd_plugins::sanitize::sanitize_svg(svg).unwrap());
                assert!(clean.contains("<svg"));
            });
            samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.mermaid_render_20nodes",
            "Mermaid 20-node flowchart render + sanitize_svg",
            samples,
            None,
            json!({"nodes": 21}),
        );
    } else {
        println!("WARN: org.refmd.mermaid .wasm not found; skipping mermaid benchmark");
    }

    // ---- 2. Math (~3.0 MiB WASM): equation render ----
    if let Some(wasm) = load_official_wasm("org.refmd.math", "refmd_plugin_math") {
        let loaded = runtime.load(&wasm).expect("load math");
        let svc = make_services(&eng_arc, ws, "org.refmd.math", vec![], &empty_grants, None);
        let mut inst = Instance::new(&runtime, &loaded, empty_grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &empty_grants);
        let eq = r"\int_{-\infty}^{\infty} e^{-x^2} dx = \sqrt{\pi} \quad \sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}";
        let _ = inst
            .request(
                "render",
                json!({ "language": "math", "source": eq, "theme": { "mode": "light" } }),
                vec![],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        let mut samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "render",
                        json!({ "language": "math", "source": eq, "theme": { "mode": "light" } }),
                        vec![],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let svg = black_box(resp["svg"].as_str().expect("math svg"));
                assert!(svg.starts_with("<svg"));
            });
            samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.math_render_equation",
            "Math LaTeX equation render to SVG",
            samples,
            None,
            json!({"wasm_bytes": wasm.len()}),
        );
    } else {
        println!("WARN: org.refmd.math .wasm not found; skipping math benchmark");
    }

    // ---- 3. Converter (~11.7 MiB WASM): export 20 KiB Markdown -> HTML & PDF ----
    let mut generated_pdf: Option<Vec<u8>> = None;
    if let Some(wasm) = load_official_wasm("org.refmd.converter", "refmd_plugin_converter") {
        let loaded = runtime.load(&wasm).expect("load converter");
        let svc = make_services(
            &eng_arc,
            ws,
            "org.refmd.converter",
            vec![],
            &empty_grants,
            None,
        );
        let mut inst = Instance::new(&runtime, &loaded, empty_grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &empty_grants);
        let md_20k = large_markdown_doc(20 * 1024);

        // Warmup HTML export
        let _ = inst
            .request(
                "process.export",
                json!({ "processor": "export-html", "title": "Perf", "text": md_20k }),
                vec![],
                PLUGIN_TIME_LIMIT,
            )
            .unwrap();
        let mut html_samples = Vec::with_capacity(5);
        for _ in 0..5 {
            let (_, took) = time(|| {
                let resp = black_box(
                    inst.request(
                        "process.export",
                        json!({ "processor": "export-html", "title": "Perf", "text": md_20k }),
                        vec![],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap(),
                );
                assert!(resp.get("content").is_some());
            });
            html_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.converter_export_html_20kib",
            "Converter process.export(export-html, 20 KiB Markdown)",
            html_samples,
            None,
            json!({"bytes": md_20k.len(), "wasm_bytes": wasm.len()}),
        );

        let mut pdf_samples = Vec::with_capacity(3);
        for _ in 0..3 {
            let (resp, took) = time(|| {
                inst.request(
                    "process.export",
                    json!({ "processor": "export-pdf", "title": "Perf", "text": md_20k }),
                    vec![],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap()
            });
            pdf_samples.push(took);
            if generated_pdf.is_none()
                && let Some(b64) = resp.get("content").and_then(Value::as_str)
                && let Ok(bytes) = Base64::decode_vec(b64)
            {
                generated_pdf = Some(bytes);
            }
        }
        emit_metric(
            "plugins",
            "plugins.converter_export_pdf_20kib",
            "Converter process.export(export-pdf, 20 KiB Markdown)",
            pdf_samples,
            None,
            json!({"bytes": md_20k.len(), "wasm_bytes": wasm.len()}),
        );
    } else {
        println!("WARN: org.refmd.converter .wasm not found; skipping converter benchmark");
    }

    // ---- 4. PDF Viewer (~4.3 MiB WASM): open + rasterize + jump-page keystroke ----
    if let (Some(wasm), Some(pdf_bytes)) = (
        load_official_wasm("org.refmd.pdf", "refmd_plugin_pdf"),
        generated_pdf,
    ) {
        let loaded = runtime.load(&wasm).expect("load pdf");
        let templates = Templates::new(&loaded.manifest.templates, &loaded.manifest.messages);

        let att_id = {
            let mut e = eng_arc.lock().unwrap();
            let (aid, rel_path) = e
                .add_named_attachment(ws, doc, "exported.pdf", &pdf_bytes, 4)
                .unwrap();
            e.set_document_text(
                ws,
                doc,
                &format!("# PDF Host\n\n![exported]({rel_path})\n"),
                4,
            )
            .unwrap();
            server.sync(&mut e).unwrap();
            aid
        };
        let att_tok = format!("{doc_tok}.{}", ItemId::from(att_id).encode());
        let mut grants = Grants::default();
        grants.0.insert(Capability::ReadDocuments);
        let svc = make_services(
            &eng_arc,
            ws,
            "org.refmd.pdf",
            vec![],
            &grants,
            Some(doc_tok.clone()),
        );
        let mut inst = Instance::new(&runtime, &loaded, grants.clone(), svc).unwrap();
        activate_instance(&mut inst, &grants);

        // Warmup 1 PDF open + rasterize before timing.
        {
            let resp = inst
                .request(
                    "view.open",
                    json!({
                        "instance": "perf-pdf",
                        "view": "pdf",
                        "attachment": att_tok
                    }),
                    vec![doc_tok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            assert!(render_view_response(&templates, &resp) > 0);
        }

        let mut open_samples = Vec::with_capacity(5);
        for _ in 0..5 {
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.open",
                        json!({
                            "instance": "perf-pdf",
                            "view": "pdf",
                            "attachment": att_tok
                        }),
                        vec![doc_tok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            open_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.pdf_open_rasterize",
            "PDF view.open (attachment.get + hayro rasterize + Base64 PNG, excl. wait & paint)",
            open_samples,
            None,
            json!({"pdf_bytes": pdf_bytes.len(), "wasm_bytes": wasm.len()}),
        );

        // Warmup + 10 alternating page jumps ("2" / "3") so state genuinely changes.
        for page_num in ["2", "3"] {
            let resp = inst
                .request(
                    "view.event",
                    json!({
                        "instance": "perf-pdf",
                        "event": { "target": "jump-page", "type": "input", "value": page_num }
                    }),
                    vec![doc_tok.clone()],
                    PLUGIN_TIME_LIMIT,
                )
                .unwrap();
            assert!(render_view_response(&templates, &resp) > 0);
        }
        let mut jump_samples = Vec::with_capacity(10);
        for i in 0..10 {
            let page_num = if i % 2 == 0 { "2" } else { "3" };
            let (_, took) = time(|| {
                let resp = inst
                    .request(
                        "view.event",
                        json!({
                            "instance": "perf-pdf",
                            "event": { "target": "jump-page", "type": "input", "value": page_num }
                        }),
                        vec![doc_tok.clone()],
                        PLUGIN_TIME_LIMIT,
                    )
                    .unwrap();
                let nodes = black_box(render_view_response(&templates, &resp));
                assert!(nodes > 0);
            });
            jump_samples.push(took);
        }
        emit_metric(
            "plugins",
            "plugins.pdf_jump_page_keystroke",
            "PDF jump-page keystroke (re-serializing Base64 PNGs, excl. wait & paint)",
            jump_samples,
            None,
            json!({"pdf_bytes": pdf_bytes.len()}),
        );
    } else {
        println!("WARN: org.refmd.pdf .wasm or sample PDF unavailable; skipping pdf benchmark");
    }
}
