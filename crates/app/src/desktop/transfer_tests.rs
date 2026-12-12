//! Importing and exporting from the workbench with the sample plugin's
//! formats (examples/plugins/sample): a picked CSV file is read by its import format
//! beside Markdown files, and a document goes out in its export format or as
//! Markdown files. Build the sample plugin first: `cargo build --release --target
//! wasm32-wasip1` in `examples/plugins/sample/`; the test is skipped without it.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::session::auth::encode_id;
use refmd_plugins::capability::Capability;

use super::tests::{init, local_backend, window_options};
use super::workbench::Workbench;

const SAMPLE: &str = "org.example.sample";

fn sample_module() -> Option<Vec<u8>> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../examples/plugins/sample/target/wasm32-wasip1/release/refmd_plugin_sample.wasm",
    ))
    .ok()
}

/// Runs the interface until `done`; plugins answer on their own threads.
fn settle(cx: &mut TestAppContext, what: &str, done: &dyn Fn(&mut TestAppContext) -> bool) {
    // A minute of real time, for machines busy with other tests.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    panic!("the workbench did not {what}");
}

#[gpui_kit::test]
fn plugin_formats_import_and_export_beside_markdown(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    let Some(module) = sample_module() else {
        assert!(
            std::env::var_os("CI").is_none()
                && std::env::var_os("REFMD_REQUIRE_PLUGIN_TESTS").is_none(),
            "the sample plugin isn't built; run `(cd examples/plugins/sample && cargo build --release --target wasm32-wasip1)`"
        );
        eprintln!("the sample plugin isn't built; build plugins/ to run this test");
        return;
    };
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let manager = backend.plugins();
    manager.install(manager.inspect(module).unwrap()).unwrap();
    for capability in [Capability::ReadDocuments, Capability::WriteDocuments] {
        manager.set_grant(SAMPLE, capability, true).unwrap();
    }
    manager.set_workspace(SAMPLE, &encode_id(&workspace), true);
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let click = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    // The workspace's dialog at its transfers, and the button `id` there.
    let choose = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            gpui_kit::component::WindowExt::close_dialog(window, cx);
            window.render_frame(cx);
            crate::shared::open_workspace_page(window, &crate::i18n::tr("transfer.title"), cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // A CSV file picked with a Markdown file goes through the plugin's
    // format, and the Markdown file through the Markdown import.
    let files = tempfile::tempdir().unwrap();
    let csv = files.path().join("ideas.csv");
    std::fs::write(&csv, "First,one\nSecond,two\n").unwrap();
    let markdown = files.path().join("Plan.md");
    std::fs::write(&markdown, "# Plan\n").unwrap();
    choose(cx, "transfer-import");
    cx.simulate_path_prompt_response(move |_| Some(vec![csv, markdown]));
    let titles = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        let mut titles: Vec<(String, String)> = engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .map(|document| (document.title, document.kind))
            .collect();
        titles.sort();
        titles
    };
    settle(cx, "import the files", &|_| titles(&engine).len() == 4);
    assert_eq!(
        titles(&engine),
        [
            ("First".to_owned(), KIND_MARKDOWN.to_owned()),
            ("Imported".to_owned(), KIND_FOLDER.to_owned()),
            ("Plan".to_owned(), KIND_MARKDOWN.to_owned()),
            ("Second".to_owned(), KIND_MARKDOWN.to_owned()),
        ]
    );

    // The open document goes out in the plugin's format, after the dialog
    // offers it beside Markdown.
    let plan = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|document| document.title == "Plan")
        .unwrap()
        .resource;
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    // The document menu keeps export formats out of the flat plugin list
    // (they live inside the single "Export…" format dialog instead).
    let flat_exports = cx.update(|cx| {
        workbench.update(cx, |wb, cx| {
            wb.plugin_document_actions(cx)
                .into_iter()
                .any(|action| matches!(action, crate::shared::plugins::ui::PluginAction::Export(_)))
        })
    });
    assert!(
        !flat_exports,
        "export formats should not clutter the flat document menu"
    );

    choose(cx, "transfer-export");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.within("export-format-select").click("input", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Export as TXT", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    click(cx, "export-confirm");
    cx.run_until_parked();
    settle(cx, "export the document", &|cx| {
        cx.did_prompt_for_new_path()
    });
    let saved = files.path().join("Plan.txt");
    let target = saved.clone();
    cx.simulate_new_path_selection(move |_| Some(target));
    settle(cx, "save the file", &|_| saved.exists());
    assert!(std::fs::read_to_string(&saved).unwrap().starts_with("Plan"));

    // Or as Markdown files (the default choice), into a new directory named after it.
    choose(cx, "transfer-export");
    click(cx, "export-confirm");
    let destination = tempfile::tempdir().unwrap();
    let chosen = destination.path().to_path_buf();
    cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
    let written = destination.path().join("Plan/Plan.md");
    settle(cx, "write the Markdown file", &|_| written.exists());
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "# Plan\n");
}

#[gpui_kit::test]
fn official_converter_plugin_imports_and_exports_end_to_end(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    if super::preview::module("refmd_plugin_converter").is_none() {
        eprintln!("the converter plugin isn't built; build plugins/ to run this test");
        return;
    }
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Import an HTML document through the bundled org.refmd.converter plugin.
    let files = tempfile::tempdir().unwrap();
    let html = files.path().join("Article.html");
    std::fs::write(
        &html,
        "<h1>Weavon Import</h1><p>Hello <strong>world</strong>.</p>",
    )
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("transfer.title"), cx);
        window.click("transfer-import", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.simulate_path_prompt_response(move |_| Some(vec![html]));
    settle(cx, "import HTML with converter", &|_| {
        engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .iter()
            .any(|doc| doc.title == "Article")
    });
    let imported_doc = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|doc| doc.title == "Article")
        .expect("imported Article document");
    let imported_text = engine
        .lock()
        .unwrap()
        .document_text(workspace, imported_doc.resource)
        .unwrap();
    assert!(imported_text.contains("Weavon Import"), "{imported_text}");
    assert!(imported_text.contains("**world**"), "{imported_text}");

    // Export the imported Markdown document to DOCX via org.refmd.converter.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(imported_doc.resource.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let docx_processor = workbench.read_with(cx, |wb, cx| {
        wb.plugin_actions(cx)
            .into_iter()
            .find_map(|action| match action {
                crate::shared::plugins::ui::PluginAction::Export(proc)
                    if proc.plugin == "org.refmd.converter" && proc.id == "export-docx" =>
                {
                    Some(proc)
                }
                _ => None,
            })
            .expect("export-docx processor from org.refmd.converter")
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.export_document(docx_processor.clone(), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    settle(cx, "export DOCX with converter", &|cx| {
        cx.did_prompt_for_new_path()
    });
    let saved = files.path().join("Article.docx");
    let target = saved.clone();
    cx.simulate_new_path_selection(move |_| Some(target));
    settle(cx, "save exported DOCX", &|_| saved.exists());
    let bytes = std::fs::read(&saved).unwrap();
    assert!(bytes.starts_with(b"PK\x03\x04"), "expected DOCX ZIP magic");
}
