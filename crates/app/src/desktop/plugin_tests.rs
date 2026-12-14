//! The sample plugin (examples/plugins/sample) in the desktop workbench: a document
//! of its type, its pane, decorations, insertion at the caret, and its
//! conversion, import, and export formats (docs/plugins.md, section 6).
//! Build it first: `cargo build --release --target wasm32-wasip1`
//! in `examples/plugins/sample/`; the test is skipped without it.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::plugins::DataPlace;
use refmd_engine::session::auth::encode_id;
use refmd_plugins::capability::Capability;

use super::tests::{init, local_backend, window_options};
use super::workbench::Workbench;
use crate::shared::plugins::ui::PluginAction;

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
    panic!("the plugin did not {what}");
}

#[gpui_kit::test]
fn plugins_contribute_document_types_panes_decorations_and_processing(cx: &mut TestAppContext) {
    init(cx);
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
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "# Plan\nTODO ship\n", 3)
            .unwrap();
        plan
    };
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
    let run = |cx: &mut TestAppContext, action: PluginAction| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.run_plugin_action(action, window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
    };
    let action = |cx: &mut TestAppContext, title: &str| {
        cx.read(|cx| {
            let workbench = workbench.read(cx);
            workbench
                .plugin_actions(cx)
                .into_iter()
                .find(|action| action.title() == title)
                .unwrap_or_else(|| panic!("no plugin action {title:?}"))
        })
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let body = cx.read(|cx| workbench.read(cx).editor().unwrap().read(cx).body().clone());

    // Every contribution is offered in the command palette.
    let titles: Vec<String> = cx.read(|cx| {
        workbench
            .read(cx)
            .plugin_actions(cx)
            .iter()
            .map(PluginAction::title)
            .collect()
    });
    for title in [
        "Insert greeting",
        "New Counter",
        "Show Outline",
        "Shout",
        "Import CSV files…",
        "Export as TXT…",
    ] {
        assert!(
            titles.iter().any(|found| found == title),
            "{title}: {titles:?}"
        );
    }

    // Decorations are drawn over the text: the heading and the TODO.
    let editor = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    settle(cx, "decorate", &|cx| {
        cx.read(|cx| editor.read(cx).plugin_ranges(cx).len() == 2)
    });
    let ranges = cx.read(|cx| editor.read(cx).plugin_ranges(cx));
    assert!(
        ranges.contains(&(0..6)) && ranges.contains(&(7..11)),
        "{ranges:?}"
    );

    // The outline pane shows beside the editor, with the document's headings.
    let pane = action(cx, "Show Outline");
    run(cx, pane);
    let outline = cx.read(|cx| workbench.read(cx).plugins.panes[0].1.clone());
    settle(cx, "show its pane", &|cx| {
        cx.read(|cx| outline.read(cx).text().contains("Plan"))
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("plugin-panes").visible());
    })
    .unwrap();

    // The command inserts text at the caret, and the caret follows it.
    let end = "# Plan\nTODO ship\n".len();
    cx.update(|cx| body.update(cx, |body, cx| body.set_selected_range(end..end, cx)));
    let greet = action(cx, "Insert greeting");
    run(cx, greet);
    settle(cx, "insert text", &|cx| {
        cx.read(|cx| body.read(cx).value().ends_with("Hello"))
    });
    settle(cx, "move the caret", &|cx| {
        cx.read(|cx| body.read(cx).cursor() == end + "Hello".len())
    });
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .document_text(workspace, plan)
            .unwrap(),
        "# Plan\nTODO ship\nHello"
    );

    // A conversion replaces the document's text.
    let shout = action(cx, "Shout");
    run(cx, shout);
    settle(cx, "convert the document", &|cx| {
        cx.read(|cx| body.read(cx).value().as_str() == "# PLAN\nTODO SHIP\nHELLO")
    });

    // An export format makes a file, which the user saves.
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("Plan.txt");
    let export = action(cx, "Export as TXT…");
    run(cx, export);
    settle(cx, "export the document", &|cx| {
        cx.did_prompt_for_new_path()
    });
    let target = saved.clone();
    cx.simulate_new_path_selection(move |_| Some(target));
    settle(cx, "save the file", &|_| saved.exists());
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "Plan\n\n# PLAN\nTODO SHIP\nHELLO"
    );

    // An import format reads a file into documents in their folders.
    let csv = directory.path().join("ideas.csv");
    std::fs::write(&csv, "First,one\nSecond,two\n").unwrap();
    let import = action(cx, "Import CSV files…");
    run(cx, import);
    cx.run_until_parked();
    cx.simulate_path_prompt_response(move |_| Some(vec![csv]));
    let imported = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        let engine = engine.lock().unwrap();
        let documents = engine.documents(workspace).unwrap();
        let folder = documents
            .iter()
            .find(|d| d.title == "Imported")
            .map(|d| d.resource);
        documents
            .iter()
            .filter(|d| d.parent.is_some() && d.parent == folder)
            .map(|d| {
                (
                    d.title.clone(),
                    engine.document_text(workspace, d.resource).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    settle(cx, "import the file", &|_| imported(&engine).len() == 2);
    let mut found = imported(&engine);
    found.sort();
    assert_eq!(
        found,
        vec![
            ("First".to_owned(), "one".to_owned()),
            ("Second".to_owned(), "two".to_owned())
        ]
    );

    // A document of the plugin's type opens in the plugin's view, with its
    // data in the document's collaborative state.
    let counter = action(cx, "New Counter");
    run(cx, counter);
    let view = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .active_tab()
                .and_then(|open| open.view.clone())
        })
    };
    settle(cx, "open its document", &|cx| {
        view(cx).is_some_and(|view| cx.read(|cx| view.read(cx).text().contains("Count: 0")))
    });
    let shown = view(cx).unwrap();
    cx.update(|cx| shown.update(cx, |view, cx| view.press("add", cx)));
    settle(cx, "count", &|cx| {
        cx.read(|cx| shown.read(cx).text().contains("Count: 1"))
    });
    let counter = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|d| d.kind == "org.example.sample/counter")
        .expect("a counter document")
        .resource;
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .plugin_data(workspace, DataPlace::Document(counter), SAMPLE)
            .unwrap()
            .as_deref(),
        Some("1")
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("plugin-document-view").visible());
    })
    .unwrap();

    // Its background task runs at its interval, in the workspace's plugin
    // data, while the workbench is open.
    let runs = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        engine
            .lock()
            .unwrap()
            .plugin_data(workspace, DataPlace::Workspace, SAMPLE)
            .unwrap()
            .and_then(|text| text.parse::<u64>().ok())
            .unwrap_or(0)
    };
    assert_eq!(runs(&engine), 0);
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_secs(61));
        cx.run_until_parked();
    }
    settle(cx, "run its task", &|cx| {
        cx.executor().advance_clock(Duration::from_secs(61));
        runs(&engine) >= 1
    });

    // Without the plugin, the document says which plugin it needs.
    manager.set_enabled(SAMPLE, false);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.close_active_tab_for_test(window, cx);
            workbench.open_document(counter.into(), window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("plugin-missing").visible());
    })
    .unwrap();
}

/// The official journal, installed and turned on with nothing granted: a
/// new journal opens in its view, where an entry is written with the time,
/// edited, and deleted, in the document's Markdown.
#[gpui_kit::test]
fn the_journal_keeps_timestamped_entries_in_its_document(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.journal").is_none() {
        eprintln!("the official plugins aren't built; build plugins/ to run this test");
        return;
    }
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
    let new_journal = cx.read(|cx| {
        workbench
            .read(cx)
            .plugin_actions(cx)
            .into_iter()
            .find(|action| action.title() == "New Journal")
            .expect("New Journal is offered")
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.run_plugin_action(new_journal, window, cx)
        })
    })
    .unwrap();
    let view = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .active_tab()
                .and_then(|open| open.view.clone())
        })
    };
    settle(cx, "open the journal", &|cx| {
        view(cx).is_some_and(|view| cx.read(|cx| !view.read(cx).markup().is_empty()))
    });
    let shown = view(cx).unwrap();
    let text = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        let engine = engine.lock().unwrap();
        let journal = engine
            .documents(workspace)
            .unwrap()
            .into_iter()
            .find(|d| d.kind == "org.refmd.journal/journal")
            .expect("a journal")
            .resource;
        engine.document_text(workspace, journal).unwrap()
    };

    // Written in the box, the entry is a line of the day's section.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-draft", cx);
        window.input("Hello #idea", cx);
        window.click("plugin-add", cx);
    })
    .unwrap();
    settle(cx, "add the entry", &|_| {
        text(&engine).contains(" Hello #idea\n")
    });
    let written = text(&engine);
    let lines: Vec<&str> = written.lines().collect();
    assert!(lines[0].starts_with("## 20"), "{written}");
    assert!(
        lines[2].starts_with("- ") && lines[2][2..7].contains(':'),
        "{written}"
    );
    // An entry shows as the Markdown of a card.
    fn has_markdown(nodes: &[crate::shared::plugins::markup::Node], text: &str) -> bool {
        use crate::shared::plugins::markup::Node;
        nodes.iter().any(|node| match node {
            Node::Element(element) => {
                (element.tag == "refmd-markdown" && element.text() == text)
                    || has_markdown(&element.children, text)
            }
            Node::Text(_) => false,
        })
    }
    // The identifier of the first entry.
    fn first_entry(nodes: &[crate::shared::plugins::markup::Node]) -> Option<String> {
        use crate::shared::plugins::markup::Node;
        nodes.iter().find_map(|node| match node {
            Node::Element(element) => element
                .id()
                .and_then(|id| id.strip_prefix("entry:"))
                .map(str::to_owned)
                .or_else(|| first_entry(&element.children)),
            Node::Text(_) => None,
        })
    }
    let card = |cx: &mut TestAppContext, text: &str| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .ok();
        cx.read(|cx| {
            let view = shown.read(cx);
            !view.busy() && has_markdown(&view.all_rendered_nodes(), text)
        })
    };
    settle(cx, "show the entry", &|cx| card(cx, "Hello #idea"));
    // The box is empty again.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        use gpui_kit::test::TestQueryExt as _;
        let values: Vec<Option<String>> = window
            .find_all_by_label("New entry")
            .into_iter()
            .map(|field| field.value().map(str::to_owned))
            .collect();
        assert!(values.contains(&Some(String::new())), "{values:?}");
    })
    .unwrap();

    // Edited from its menu, the entry keeps its time.
    let id = shown
        .read_with(cx, |view, _| first_entry(&view.all_rendered_nodes()))
        .expect("an entry");
    cx.update(|cx| shown.update(cx, |view, cx| view.press(&format!("edit:{id}"), cx)));
    settle(cx, "start editing", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .ok();
        cx.read(|cx| {
            let nodes = shown.read(cx).all_rendered_nodes();
            crate::shared::plugins::markup::element_by_id(&nodes, "edit-text").is_some()
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-edit-text", cx);
        window.press("ctrl-a", cx);
        window.input("Hello again", cx);
        window.click("plugin-save-edit", cx);
    })
    .unwrap();
    settle(cx, "save the edit", &|_| {
        text(&engine).contains(" Hello again\n")
    });
    assert_eq!(
        &text(&engine)[..written.find(" Hello").unwrap()],
        &written[..written.find(" Hello").unwrap()]
    );

    // Deleted, it takes its day with it.
    settle(cx, "show the edit", &|cx| card(cx, "Hello again"));
    let id = shown
        .read_with(cx, |view, _| first_entry(&view.all_rendered_nodes()))
        .expect("an entry");
    cx.update(|cx| shown.update(cx, |view, cx| view.press(&format!("delete:{id}"), cx)));
    settle(cx, "delete the entry", &|_| text(&engine).trim().is_empty());
}

/// A journal is created from the file tree, in a folder from the folder's
/// menu and at the top from the menu below the rows, and from a new, empty
/// tab, as well as from the command palette.
#[gpui_kit::test]
fn journals_are_created_from_the_tree_and_an_empty_tab(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_FOLDER;

    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.journal").is_none() {
        eprintln!("the official plugins aren't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let folder = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Diary", KIND_FOLDER, None, 3)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let journals = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .filter(|d| d.kind == "org.refmd.journal/journal")
            .map(|d| d.parent)
            .collect::<Vec<_>>()
    };

    // The folder's menu offers New Journal after New document and New
    // folder, and creates it in the folder.
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
        window.render_frame(cx);
        let center = window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some("Diary"))
            .expect("the folder's row")
            .bounds()
            .center();
        window.pointer_down(center, gpui_kit::MouseButton::Right, cx);
        window.pointer_up(center, gpui_kit::MouseButton::Right, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
        window.render_frame(cx);
        let labels: Vec<String> = window
            .find_all_by_role(gpui_kit::Role::MenuItem)
            .into_iter()
            .filter_map(|item| item.label().map(str::to_owned))
            .collect();
        let at = |label: &str| labels.iter().position(|found| found == label);
        assert!(
            at("New folder") < at("New Journal") && at("New Journal").is_some(),
            "{labels:?}"
        );
        let item = window
            .find_all_by_label("New Journal")
            .into_iter()
            .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
            .expect("New Journal in the folder's menu")
            .bounds()
            .center();
        window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    settle(cx, "create the journal in the folder", &|_| {
        journals(&engine) == vec![Some(folder)]
    });
    settle(cx, "open it", &|cx| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .active_tab()
                .is_some_and(|open| open.view.is_some())
        })
    });

    // Below the rows, the tree's menu creates one at the workspace's top.
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::TestEventExt as _;
        window.render_frame(cx);
        let center = window.find("files-empty-area").bounds().center();
        window.pointer_down(center, gpui_kit::MouseButton::Right, cx);
        window.pointer_up(center, gpui_kit::MouseButton::Right, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
        window.render_frame(cx);
        let item = window
            .find_all_by_label("New Journal")
            .into_iter()
            .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
            .expect("New Journal below the rows")
            .bounds()
            .center();
        window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    settle(cx, "create a journal at the top", &|_| {
        journals(&engine).contains(&None)
    });

    // A new, empty tab offers it beside a new document.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.folder = None;
            workbench.new_tab(window, cx)
        });
        window.render_frame(cx);
        window.click("empty-new-org.refmd.journal/journal", cx);
    })
    .unwrap();
    settle(cx, "create a journal from the empty tab", &|_| {
        journals(&engine).len() == 3
    });
}

/// A document of a plugin's type shows its text as Markdown from the
/// document menu, and its plugin's view again; without its plugin, the
/// screen that says so shows the text too.
#[gpui_kit::test]
fn typed_documents_open_as_markdown(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.journal").is_none() {
        eprintln!("the official plugins aren't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let journal = {
        let mut engine = engine.lock().unwrap();
        let journal = engine
            .create_document(workspace, "Journal", "org.refmd.journal/journal", None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, journal, "## 2026-12-07\n\n- 10:00 Hello\n", 3)
            .unwrap();
        journal
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(journal.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let pane = cx.read(|cx| workbench.read(cx).layout().panes()[0].id);
    let showing = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            (
                window.try_find("plugin-document-view").is_some(),
                window.try_find("source-content").is_some()
                    && workbench
                        .read(cx)
                        .active_tab()
                        .and_then(|open| open.rendered.as_ref())
                        .is_some_and(|r| r.read(cx).text().contains("- 10:00 Hello")),
            )
        })
        .unwrap()
    };
    assert_eq!(showing(cx), (true, false));
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.show_as_text(pane, true, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    settle(cx, "show the text", &|cx| showing(cx).1);
    assert!(!showing(cx).0);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.show_as_text(pane, false, window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert!(showing(cx).0);

    // Without the plugin.
    backend.plugins().set_enabled("org.refmd.journal", false);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_shared_plugin_enabled(workspace.into(), "org.refmd.journal", false, cx);
            workbench.close_active_tab_for_test(window, cx);
            workbench.open_document(journal.into(), window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-missing-text", cx);
    })
    .unwrap();
    settle(cx, "show the text without the plugin", &|cx| showing(cx).1);
}

/// A document of a plugin's type opens in one pane even where documents
/// open as a split view, and a split view's view closes when its pane
/// shows one.
#[gpui_kit::test]
fn typed_documents_open_without_a_split_view(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.journal").is_none() {
        eprintln!("the official plugins aren't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (plan, journal) = {
        let mut engine = engine.lock().unwrap();
        (
            engine
                .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
                .unwrap(),
            engine
                .create_document(workspace, "Journal", "org.refmd.journal/journal", None, 3)
                .unwrap(),
        )
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let panes = |cx: &mut TestAppContext| cx.read(|cx| workbench.read(cx).layout().panes().len());
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.editing.open_mode = crate::shared::layout::OpenMode::Split;
            workbench.open_document(journal.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx), 1, "a journal opens alone");
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx), 2, "Markdown opens as a split view");
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(journal.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        panes(cx),
        1,
        "the split view's view closes beside a journal"
    );
}

/// A plugin installed from its module, granted nothing, shows views of its
/// own in a tab and in the right sidebar, lists, creates, and opens
/// documents of its own type in the workspace shown, and opens its view
/// from a command (docs/plugins.md, sections 2.4 and 6.10).
#[gpui_kit::test]
fn plugins_open_views_of_their_own_and_their_documents(cx: &mut TestAppContext) {
    init(cx);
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
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let action = |cx: &mut TestAppContext, title: &str| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .plugin_actions(cx)
                .into_iter()
                .find(|action| action.title() == title)
                .unwrap_or_else(|| panic!("no plugin action {title:?}"))
        })
    };
    let run = |cx: &mut TestAppContext, action: PluginAction| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.run_plugin_action(action, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let frame = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    let view = |cx: &mut TestAppContext, id: &str| {
        cx.read(|cx| workbench.read(cx).own_view_entity(SAMPLE, id))
    };
    let heading = |cx: &mut TestAppContext| {
        view(cx, "dashboard").and_then(|view| {
            cx.read(|cx| {
                crate::shared::plugins::markup::element_by_id(view.read(cx).markup(), "counters")
                    .map(|heading| heading.text())
            })
        })
    };
    let counters = |engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>| {
        engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .filter(|d| d.kind == "org.example.sample/counter")
            .map(|d| d.resource)
            .collect::<Vec<_>>()
    };

    // In a tab, from the command palette.
    let chosen = action(cx, "Open Dashboard");
    run(cx, chosen);
    settle(cx, "show the dashboard in a tab", &|cx| {
        frame(cx);
        heading(cx).as_deref() == Some("Counters: 0")
    });
    let tab_title = cx.read(|cx| {
        let workbench = workbench.read(cx);
        workbench.tab_title(workbench.layout().active_tab().unwrap())
    });
    assert_eq!(tab_title, "Dashboard");

    // It creates a document of its own type, and opens it in a new tab.
    let dashboard = view(cx, "dashboard").unwrap();
    cx.update(|cx| dashboard.update(cx, |view, cx| view.press("new-counter", cx)));
    settle(cx, "create a counter", &|cx| {
        frame(cx);
        heading(cx).as_deref() == Some("Counters: 1")
    });
    let counter = counters(&engine)[0];
    cx.update(|cx| dashboard.update(cx, |view, cx| view.press("open-first", cx)));
    settle(cx, "open the counter", &|cx| {
        frame(cx);
        cx.read(|cx| {
            workbench
                .read(cx)
                .layout()
                .active_tab()
                .and_then(|tab| tab.document())
        })
        .is_some_and(|(_, resource)| resource == counter.into())
    });
    let tabs = cx.read(|cx| workbench.read(cx).layout().focused_pane().tabs.len());
    assert_eq!(
        tabs, 2,
        "the counter opens in a new tab beside the dashboard"
    );

    // Its command shows the dashboard's tab again.
    let chosen = action(cx, "Open the dashboard");
    run(cx, chosen);
    settle(cx, "show the dashboard again", &|cx| {
        frame(cx);
        cx.read(|cx| {
            workbench
                .read(cx)
                .layout()
                .active_tab()
                .is_some_and(|tab| tab.plugin_view.is_some())
        })
    });

    // In the right sidebar, with a button in its header and the plugin's
    // own icon for the dashboard.
    let chosen = action(cx, "Open Sample notes");
    run(cx, chosen);
    settle(cx, "show the notes in the sidebar", &|cx| {
        frame(cx);
        view(cx, "notes").is_some_and(|view| {
            cx.read(|cx| {
                Some(view.read(cx).text())
                    .as_deref()
                    .is_some_and(|text| text.starts_with("Changes: "))
            })
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("plugin-side-view").is_some());
        assert!(
            window
                .try_find("view-plugin-org.example.sample-notes")
                .is_some()
        );
    })
    .unwrap();
    let icon = cx.read(|cx| {
        workbench
            .read(cx)
            .own_views()
            .into_iter()
            .find(|own| own.id == "dashboard")
            .unwrap()
            .icon
    });
    assert!(matches!(
        icon,
        crate::shared::plugins::icon::PluginIcon::Svg(_)
    ));
}

/// A plugin's commands, granted nothing, in the ribbon, in the file tree's
/// menus of documents and folders, in the document menu, and in the
/// editor's menu, each run on what it was chosen for.
#[gpui_kit::test]
fn plugins_put_commands_in_the_ribbon_and_menus(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_FOLDER;

    init(cx);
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
    let (folder, plan, notes) = {
        let mut engine = engine.lock().unwrap();
        (
            engine
                .create_document(workspace, "Folder", KIND_FOLDER, None, 3)
                .unwrap(),
            engine
                .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
                .unwrap(),
            engine
                .create_document(workspace, "Notes", KIND_MARKDOWN, None, 3)
                .unwrap(),
        )
    };
    backend.changed();
    let manager = backend.plugins();
    manager.install(manager.inspect(module).unwrap()).unwrap();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let data = |resource| {
        engine
            .lock()
            .unwrap()
            .plugin_data(workspace, DataPlace::Document(resource), SAMPLE)
            .unwrap()
    };
    let choose = |cx: &mut TestAppContext, row: &str, label: &str| {
        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
            window.render_frame(cx);
            let center = window
                .find_all_by_role(gpui_kit::Role::TreeItem)
                .into_iter()
                .find(|item| item.label() == Some(row))
                .expect("the row")
                .bounds()
                .center();
            window.pointer_down(center, gpui_kit::MouseButton::Right, cx);
            window.pointer_up(center, gpui_kit::MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
            window.render_frame(cx);
            let item = window
                .find_all_by_label(label)
                .into_iter()
                .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
                .unwrap_or_else(|| panic!("{label} in the menu of {row}"))
                .bounds()
                .center();
            window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
            window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
        })
        .unwrap();
    };

    // The ribbon's button opens the dashboard.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ribbon-plugin-org.example.sample-open-dashboard", cx);
    })
    .unwrap();
    settle(cx, "open the dashboard from the ribbon", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.read(|cx| {
            workbench
                .read(cx)
                .own_view_entity(SAMPLE, "dashboard")
                .is_some()
        })
    });

    // The file tree's menus, on the row's document or folder.
    choose(cx, "Plan", "Stamp");
    settle(cx, "stamp the document", &|_| {
        data(plan).as_deref() == Some("\"stamped\"")
    });
    choose(cx, "Folder", "Mark folder");
    settle(cx, "mark the folder", &|_| {
        data(folder).as_deref() == Some("\"marked\"")
    });

    // The document menu and the editor's menu, on the open document.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(notes.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let offered: Vec<String> = cx.update(|cx| {
        workbench.update(cx, |workbench, cx| {
            workbench
                .plugin_document_actions(cx)
                .iter()
                .map(PluginAction::title)
                .collect()
        })
    });
    assert!(offered.contains(&"Stamp".to_owned()), "{offered:?}");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let focus = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.as_ref())
            .map(|r| gpui_kit::Focusable::focus_handle(r.read(cx), cx))
            .unwrap();
        window.focus(&focus, cx);
        window.dispatch_action(
            Box::new(crate::shared::editor::RunPluginCommand {
                plugin: SAMPLE.into(),
                command: "stamp".into(),
                link: None,
                tag: None,
            }),
            cx,
        );
    })
    .unwrap();
    settle(cx, "stamp the open document", &|_| {
        data(notes).as_deref() == Some("\"stamped\"")
    });
}

/// A plugin that asks is told when a document is opened and saved, which
/// the request gives it, and when the workspace's documents change.
#[gpui_kit::test]
fn plugins_are_told_of_documents_opened_saved_and_changed(cx: &mut TestAppContext) {
    init(cx);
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
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let manager = backend.plugins();
    manager.install(manager.inspect(module).unwrap()).unwrap();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let data = || {
        engine
            .lock()
            .unwrap()
            .plugin_data(workspace, DataPlace::Document(plan), SAMPLE)
            .unwrap()
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    settle(cx, "be told of the document opened", &|_| {
        data().as_deref() == Some("\"opened\"")
    });
    cx.update_window(handle, |_, window, cx| {
        let editor = workbench.read(cx).editor().unwrap().clone();
        let body = editor.read(cx).body().clone();
        body.update(cx, |body, cx| body.set_value("Changed", window, cx));
        editor.update(cx, |editor, cx| editor.save_now(cx));
    })
    .unwrap();
    settle(cx, "be told of the document saved", &|_| {
        data().as_deref() == Some("\"saved\"")
    });

    // The workspace's documents change: the plugin counts it.
    let chosen = cx.read(|cx| {
        workbench
            .read(cx)
            .plugin_actions(cx)
            .into_iter()
            .find(|action| action.title() == "Open Sample notes")
            .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.run_plugin_action(chosen, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    engine
        .lock()
        .unwrap()
        .create_document(workspace, "Later", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    cx.update(|cx| workbench.update(cx, |workbench, cx| workbench.refresh_lists(cx)));
    let notes =
        |cx: &mut TestAppContext| cx.read(|cx| workbench.read(cx).own_view_entity(SAMPLE, "notes"));
    settle(cx, "be told the documents changed", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let Some(view) = notes(cx) else { return false };
        cx.update(|cx| view.update(cx, |view, cx| view.reopen(cx)));
        cx.run_until_parked();
        cx.read(|cx| {
            Some(view.read(cx).text())
                .as_deref()
                .is_some_and(|text| text != "Changes: 0")
        })
    });
}

#[gpui_kit::test]
fn official_plugin_slides_preview_opens_and_renders_deck(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.slides").is_none() {
        eprintln!("org.refmd.slides isn't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let slides_doc = {
        let mut engine = engine.lock().unwrap();
        let doc = engine
            .create_document(workspace, "Slides", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                doc,
                "---\nslides: true\ntheme: gaia\npaginate: true\n---\n\n# First Slide\n\n---\n\n# Second Slide\n",
                3,
            )
            .unwrap();
        doc
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(slides_doc.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    settle(cx, "slides preview to open and render", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mode = workbench.read(cx).mode();
            let has_preview = window
                .try_find("plugin-preview-org.refmd.slides-slides")
                .is_some();
            let has_next = window.try_find("plugin-next").is_some();
            let has_err = window.try_find("plugin-error").is_some();
            has_preview
                && has_next
                && !has_err
                && mode == Some(crate::shared::layout::Mode::Preview)
        })
        .unwrap()
    });
    // Click next slide button and verify it advances to slide 2.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-next", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "slides next button to advance", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-prev").is_some() && window.try_find("plugin-error").is_none()
        })
        .unwrap()
    });
}

#[gpui_kit::test]
fn official_plugin_bases_queries_documents_and_switches_views(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.bases").is_none() {
        eprintln!("org.refmd.bases isn't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    // Grant documents:read and workspace access to org.refmd.bases.
    backend
        .plugins()
        .set_grant(
            "org.refmd.bases",
            refmd_plugins::capability::Capability::ReadDocuments,
            true,
        )
        .unwrap();
    backend.plugins().set_workspace(
        "org.refmd.bases",
        &crate::shared::model::ItemId::from(workspace).encode(),
        true,
    );
    let base_doc = {
        let mut engine = engine.lock().unwrap();
        let note = engine
            .create_document(workspace, "Project Alpha", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                note,
                "---\nstatus: Active\ntags: [project]\n---\n\n- [x] Done\n- [ ] Todo\n",
                3,
            )
            .unwrap();
        let base = engine
            .create_document(workspace, "Projects Base", "org.refmd.bases/base", None, 4)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                base,
                "```json\n{\"view\":\"table\",\"tag\":\"project\",\"group_by\":\"status\"}\n```\n",
                4,
            )
            .unwrap();
        base
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(base_doc.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    settle(cx, "bases view to render queried rows", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let has_view = window.try_find("plugin-document-view").is_some();
            let has_views_btn = window.try_find("plugin-toggle-views").is_some();
            let has_err = window.try_find("plugin-error").is_some();
            has_view && has_views_btn && !has_err
        })
        .unwrap()
    });
    // Open the view selector popover and switch to Kanban layout.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-toggle-views", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "bases view selector popover to open", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-view-kanban").is_some()
        })
        .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-view-kanban", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "bases view switch to persist kanban", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let text = engine
            .lock()
            .unwrap()
            .document_text(workspace, base_doc)
            .unwrap_or_default();
        text.contains("\"kanban\"")
    });
}

#[gpui_kit::test]
fn official_plugin_canvas_renders_board_and_adds_card(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    if backend.plugins().plugin("org.refmd.canvas").is_none() {
        eprintln!("org.refmd.canvas isn't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let canvas_doc = {
        let mut engine = engine.lock().unwrap();
        let doc = engine
            .create_document(workspace, "Board", "org.refmd.canvas/canvas", None, 3)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                doc,
                "```json\n{\"version\":2,\"nodes\":[{\"id\":\"a\",\"type\":\"text\",\"x\":100,\"y\":80,\"width\":200,\"height\":100,\"text\":\"Alpha\"},{\"id\":\"b\",\"type\":\"text\",\"x\":420,\"y\":260,\"width\":200,\"height\":100,\"text\":\"Beta\"}],\"edges\":[]}\n```\n",
                3,
            )
            .unwrap();
        doc
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(canvas_doc.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    settle(cx, "canvas view to render", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let has_view = window.try_find("plugin-document-view").is_some();
            let has_add = window.try_find("plugin-add-card").is_some();
            let has_a = window.try_find("plugin-node:a").is_some();
            let has_b = window.try_find("plugin-node:b").is_some();
            let has_err = window.try_find("plugin-error").is_some();
            has_view && has_add && has_a && has_b && !has_err
        })
        .unwrap()
    });
    // Nodes must preserve CSS `position: absolute` at their `(x, y)` coordinates
    // rather than being stacked in normal flow by `.relative()`.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let a = window.find("plugin-node:a").bounds();
        let b = window.find("plugin-node:b").bounds();
        assert!(
            b.origin.x - a.origin.x > gpui_kit::px(250.),
            "expected node b to be positioned ~320px right of node a: a={a:?} b={b:?}"
        );
        assert!(
            b.origin.y - a.origin.y > gpui_kit::px(120.),
            "expected node b to be positioned ~180px below node a: a={a:?} b={b:?}"
        );
    })
    .unwrap();
    // Selecting node A exposes the selection bar outside `#stage`; clicking a
    // color swatch and connect must keep selection intact and persist changes.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-node:a", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas selection bar to appear", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-color:1").is_some()
                && window.try_find("plugin-act-connect").is_some()
        })
        .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-color:1", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas color swatch to persist", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let text = engine
            .lock()
            .unwrap()
            .document_text(workspace, canvas_doc)
            .unwrap_or_default();
        text.contains("\"color\": \"1\"") || text.contains("\"color\":\"1\"")
    });
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-act-connect", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas connecting banner to appear", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-cancel-connect").is_some()
        })
        .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-node:b", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas edge from a to b to persist", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let text = engine
            .lock()
            .unwrap()
            .document_text(workspace, canvas_doc)
            .unwrap_or_default();
        text.contains("\"fromNode\"") && text.contains("\"toNode\"")
    });
    // Opening the note picker and clicking its search field must NOT dismiss
    // the picker via the backdrop scrim.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-add-note", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas note picker to open", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-note-filter").is_some()
        })
        .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-note-filter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("plugin-note-filter").is_some(),
            "clicking inside the note picker input must not close the picker"
        );
        window.click("plugin-close-note-picker", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas note picker to close", &|cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("plugin-note-filter").is_none()
        })
        .unwrap()
    });
    // Click add-card in the dock and verify a new JSON Canvas text node is persisted.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-add-card", cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, "canvas add-card to persist new text node", &|cx| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let text = engine
            .lock()
            .unwrap()
            .document_text(workspace, canvas_doc)
            .unwrap_or_default();
        text.contains("\"card-")
    });
}
