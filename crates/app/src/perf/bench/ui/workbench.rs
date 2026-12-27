use std::collections::BTreeSet;
use std::hint::black_box;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

use crate::perf::bench::{emit_metric, is_full_mode, large_markdown_doc, time};
use crate::shared::model::ItemId;
use crate::shared::workbench::Workbench;

#[gpui_kit::test]
#[ignore = "perf measurement"]
fn ui_workbench_expanded_tree_and_links_frames(cx: &mut TestAppContext) {
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let doc_count: usize = if is_full_mode() { 1_500 } else { 500 };
    let dir = tempfile::tempdir().unwrap();
    let (backend, engine) =
        crate::desktop::tests::local_backend_on_disk(&dir.path().join("workbench.db"));
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("ManyDocs", 2)
        .unwrap();
    backend.changed();

    let (folders, active_doc) = {
        let mut eng = engine.lock().unwrap();
        let mut folders = Vec::new();
        for f in 0..20 {
            folders.push(
                eng.create_document(workspace, &format!("Folder {f:02}"), KIND_FOLDER, None, 3)
                    .unwrap(),
            );
        }
        let mut created_docs = Vec::with_capacity(doc_count);
        for i in 0..doc_count {
            let parent = folders[i % folders.len()];
            let d = eng
                .create_document(
                    workspace,
                    &format!("Note {i:04} Project"),
                    KIND_MARKDOWN,
                    Some(parent),
                    3,
                )
                .unwrap();
            created_docs.push(d);
        }
        // Populate active_doc with exact-title unlinked mentions AND real
        // refmd://items/... outgoing links so RightView::Links renders real items.
        let ws_enc = ItemId::from(workspace).encode();
        let mut body = large_markdown_doc(16 * 1024);
        for d in created_docs.iter().skip(1).take(10) {
            body.push_str(&format!(
                "\n- Linked [target](refmd://items/{ws_enc}/{})\n",
                ItemId::from(*d).encode()
            ));
        }
        eng.set_document_text(workspace, created_docs[0], &body, 3)
            .unwrap();
        (folders, created_docs[0])
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1200.), px(800.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            // Explicitly expand ALL folders so KeyboardTree renders all 520 / 1,520 rows!
            wb.document_tree.update(cx, |tree, cx| {
                for f in &folders {
                    tree.open.insert(ItemId::from(*f));
                }
                cx.notify();
            });
            wb.open_document(ItemId::from(active_doc), window, cx);
            wb.toggle_right_sidebar(cx);
            wb.show_right_view(crate::shared::shell::RightView::Links, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Warm up 5 frames and verify the expanded tree actually rendered all expected rows.
    for i in 0..5 {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            if i == 0 {
                let tree_items = window
                    .elements()
                    .into_iter()
                    .filter(|e| e.role() == Some(gpui_kit::Role::TreeItem))
                    .count();
                assert!(
                    tree_items >= doc_count + folders.len(),
                    "expected expanded tree to render >= {} TreeItems, got {tree_items}",
                    doc_count + folders.len()
                );
            }
        })
        .unwrap();
    }

    let mut frame_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let took = cx
            .update_window(handle, |_, window, cx| {
                workbench.update(cx, |_, cx| cx.notify());
                time(|| window.render_frame(cx)).1
            })
            .unwrap();
        frame_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.workbench_expanded_tree_frame",
        "Workbench render_frame (all folders expanded + Links sidebar)",
        frame_samples,
        Some(16.67),
        serde_json::json!({"docs": doc_count, "rows": doc_count + folders.len()}),
    );

    // Measure opening the Settings dialog (eager page + plugin view construction + render_frame).
    use gpui_kit::component::WindowExt as _;
    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let _ = wb.open_settings(None, window, cx);
            });
            window.render_frame(cx);
            window.close_dialog(cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    let mut settings_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let took = cx
            .update_window(handle, |_, window, cx| {
                time(|| {
                    let view = workbench.update(cx, |wb, cx| wb.open_settings(None, window, cx));
                    window.render_frame(cx);
                    black_box(view);
                })
                .1
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.close_dialog(cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        settings_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.open_settings_dialog",
        "Workbench::open_settings + render_frame (500-doc workspace)",
        settings_samples,
        Some(50.0),
        serde_json::json!({"docs": doc_count}),
    );
}

#[test]
#[ignore = "perf measurement"]
fn ui_desktop_engine_mutex_contention() {
    use refmd_engine::Engine;
    use refmd_engine::document::KIND_MARKDOWN;
    use refmd_engine::plugin_host::PluginScope;
    use refmd_engine::store::{DatabaseKey, Store};
    use refmd_engine::testing::LocalServer;

    // Reproduces Desktop's real Arc<Mutex<Engine>> contention between the UI
    // foreground thread reading documents/permissions and a background worker
    // running plugin queries / sync work on an on-disk SQLCipher DB.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("contention.db");
    let mut server = LocalServer::default();
    let mut eng =
        Engine::open(Store::open(&db, &DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    eng.create_account(1).unwrap();
    server.sync(&mut eng).unwrap();
    let ws = eng.create_workspace("Contend", 2).unwrap();
    server.sync(&mut eng).unwrap();
    for i in 0..100 {
        let d = eng
            .create_document(ws, &format!("Doc {i:03}"), KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(
            ws,
            d,
            &format!("---\nstatus: open\n---\n# Doc {i}\nBody content {i}."),
            3,
        )
        .unwrap();
    }
    server.sync(&mut eng).unwrap();

    let shared = Arc::new(std::sync::Mutex::new(eng));
    let stop = Arc::new(AtomicBool::new(false));
    let bg_engine = Arc::clone(&shared);
    let bg_stop = Arc::clone(&stop);

    let scope = PluginScope {
        plugin: "org.refmd.bases".into(),
        types: vec!["base".into()],
        workspaces: BTreeSet::from([ws]),
        reads: true,
        writes: false,
        writes_comments: false,
        personal: false,
        context: BTreeSet::new(),
    };

    let worker = std::thread::spawn(move || {
        while !bg_stop.load(Ordering::Relaxed) {
            let mut guard = bg_engine.lock().unwrap();
            let _ = guard.plugin_host_call(
                &scope,
                "documents.query",
                &serde_json::json!({ "fields": ["front_matter", "tags", "created", "modified"] }),
                4,
            );
            drop(guard);
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    // Give worker a moment to start contending.
    std::thread::sleep(Duration::from_millis(10));
    let mut wait_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        wait_samples.push(
            time(|| {
                let guard = shared.lock().unwrap();
                let docs = black_box(guard.documents(ws).unwrap());
                assert_eq!(docs.len(), 100);
            })
            .1,
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();

    emit_metric(
        "ui",
        "ui.desktop_mutex_contention_read",
        "UI Engine::documents() stall under concurrent plugin_query mutex lock",
        wait_samples,
        Some(16.67),
        serde_json::json!({"docs": 100}),
    );
}
