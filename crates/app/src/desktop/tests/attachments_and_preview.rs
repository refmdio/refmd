use super::super::workbench::Workbench;
use super::*;

#[gpui_kit::test]
fn previews_documents_with_rendered_math(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    use super::super::preview::Renderers;

    if super::super::preview::module("refmd_plugin_math").is_none() {
        return;
    }

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let source = "x^2 + y^2 = z^2";
    let document = {
        let mut engine = engine.lock().unwrap();
        let document = engine
            .create_document(workspace, "Formulas", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                document,
                &format!("# Pythagoras\n\n```math\n{source}\n```\n"),
                3,
            )
            .unwrap();
        document
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(document), window, cx)
        });
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert!(cx.read(|cx| workbench.read(cx).preview().is_some()));

    // The plugin renders on its own thread.
    let renderers = cx.update(Renderers::global);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let outcome = loop {
        if let Some(outcome) = renderers
            .rendered("math", &format!("{source}\n"), false)
            .or_else(|| renderers.rendered("math", source, false))
        {
            break outcome;
        }
        assert!(std::time::Instant::now() < deadline, "no rendering");
        std::thread::sleep(Duration::from_millis(50));
    };
    let built = super::super::preview::module("refmd_plugin_math").is_some();
    match outcome {
        Ok((width, height)) => assert!(width > 10. && height > 5., "{width}×{height}"),
        Err(error) if !built => assert!(error.contains("build the official plugins"), "{error}"),
        Err(error) => panic!("rendering failed: {error}"),
    }

    // The keyboard returns to the text.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-e", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).preview().is_none()));
}

#[gpui_kit::test]
fn attaches_an_image_and_shows_it_in_the_preview(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("logo.svg");
    std::fs::write(
        &path,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/><script>alert(1)</script></svg>"#,
    )
    .unwrap();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.attach_path(&path, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let text = engine
        .lock()
        .unwrap()
        .document_text(workspace, plan)
        .unwrap();
    // An image is inserted as a paragraph of its own.
    assert_eq!(text, "![logo.svg](./attachments/logo.svg)\n");
    let attachments = engine
        .lock()
        .unwrap()
        .document_attachments(workspace, plan)
        .unwrap();
    let attachment = *attachments.get("attachments/logo.svg").unwrap();
    assert!(
        engine
            .lock()
            .unwrap()
            .attachment_data(workspace, attachment)
            .unwrap()
            .is_some()
    );
    assert_eq!(engine.lock().unwrap().pending_chunks().unwrap().len(), 1);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let preview = cx.read(|cx| workbench.read(cx).preview().unwrap().clone());
    assert!(cx.read(|cx| preview.read(cx).image_ready(attachment.into(), cx)));
}

/// An attached image among other text of a paragraph is drawn below the
/// text before it, not only an image alone in its paragraph.
#[gpui_kit::test]
fn shows_an_image_among_the_text_of_a_paragraph(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/></svg>"#;
    let (attachment, path) = engine
        .lock()
        .unwrap()
        .add_named_attachment(workspace, plan, "logo.svg", svg, 4)
        .unwrap();
    let link = crate::shared::preview::attachment_link("logo.svg", &path);
    engine
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, &format!("See {link} and **this**.\n"), 5)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let image = window.find_by_label("logo.svg");
        assert_eq!(image.role(), Some(gpui_kit::Role::Image));
        assert!(image.visible());
    })
    .unwrap();
    let preview = cx.read(|cx| workbench.read(cx).preview().unwrap().clone());
    assert!(cx.read(|cx| preview.read(cx).image_ready(attachment.into(), cx)));
}

/// In rendered editing, a block the preview draws, such as an attached
/// image, lines up with the text blocks around it rather than taking the
/// preview page's padding again.
#[gpui_kit::test]
fn rendered_attachments_line_up_with_the_text(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let link = crate::shared::preview::attachment_link("logo.svg", "./attachments/logo.svg");
    engine
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, &format!("Intro\n\n{link}\n"), 4)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.set_mode(crate::shared::layout::Mode::Rendered, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let block = window.find(("rendered-block", 1usize)).bounds();
        let content = window.find("preview-content").bounds();
        // The block's own inset only, its 2-pixel edge and 8-pixel padding,
        // and none of the preview page's: 24 pixels at the sides, and 16
        // above and below the one line the missing image leaves.
        assert_eq!(content.origin.x - block.origin.x, gpui_kit::px(10.));
        assert!(content.size.height < gpui_kit::px(32.), "{content:?}");
    })
    .unwrap();
}

/// Files dropped from the system on a folder of the tree are imported into
/// it, and on the text of the open document attached where they land.
#[gpui_kit::test]
fn files_dropped_from_the_system_are_imported_and_attached(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (folder, plan) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Ship it.", 3)
            .unwrap();
        (folder, plan)
    };
    backend.changed();
    let files = tempfile::tempdir().unwrap();
    let notes = files.path().join("Ideas.md");
    std::fs::write(&notes, "# Ideas\n").unwrap();
    let picture = files.path().join("sketch.txt");
    std::fs::write(&picture, "a sketch").unwrap();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx);
            workbench.set_mode(crate::shared::layout::Mode::Source, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    // Drops `path` at `point`, as the system does.
    let drop_file =
        |cx: &mut TestAppContext,
         path: &std::path::Path,
         point: &dyn Fn(&mut gpui_kit::Window) -> gpui_kit::Point<gpui_kit::Pixels>| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let position = point(window);
                let paths = ExternalPaths(vec![path.to_path_buf()].into());
                for event in [
                    FileDropEvent::Entered { position, paths },
                    FileDropEvent::Pending { position },
                    FileDropEvent::Pending { position },
                    FileDropEvent::Submit { position },
                ] {
                    window.dispatch_event(PlatformInput::FileDrop(event), cx);
                    window.render_frame(cx);
                }
            })
            .unwrap();
            cx.run_until_parked();
        };

    drop_file(cx, &notes, &|window| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some("Projects"))
            .expect("the folder")
            .bounds()
            .center()
    });
    let imported = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|document| document.title == "Ideas")
        .map(|document| document.parent);
    assert_eq!(imported, Some(Some(folder)));

    drop_file(cx, &picture, &|window| {
        let text = window
            .find_by_label(&crate::i18n::tr("editor.text"))
            .bounds();
        gpui_kit::point(text.center().x, text.top() + gpui_kit::px(8.))
    });
    let text = engine
        .lock()
        .unwrap()
        .document_text(workspace, plan)
        .unwrap();
    assert!(text.contains("sketch.txt"), "{text}");
}

/// Files dropped from the system onto a journal view are encrypted and
/// attached into the journal composer rather than the hidden Markdown editor.
#[gpui_kit::test]
fn files_dropped_on_journal_attach_to_composer(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};

    init(cx);
    let (backend, engine) = local_backend();
    if !backend
        .plugins()
        .plugins()
        .iter()
        .any(|plugin| plugin.manifest.id == "org.refmd.journal")
    {
        eprintln!("the Journal plugin isn't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let journal = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Daily", "org.refmd.journal/journal", None, 3)
        .unwrap();
    backend.changed();

    let files = tempfile::tempdir().unwrap();
    let photo = files.path().join("photo.txt");
    std::fs::write(&photo, "journal attachment").unwrap();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(journal.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Wait for the journal plugin view (running on its own thread) to render.
    let mut composer_center = None;
    for _ in 0..500 {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            composer_center = window
                .try_find_by_label("New entry")
                .map(|node| node.bounds().center());
        })
        .unwrap();
        if composer_center.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    let position = composer_center.expect("journal composer rendered");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let paths = ExternalPaths(vec![photo.clone()].into());
        for event in [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Pending { position },
            FileDropEvent::Pending { position },
            FileDropEvent::Submit { position },
        ] {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
            window.render_frame(cx);
        }
    })
    .unwrap();
    cx.run_until_parked();

    // The attachment link goes to the composer draft, not directly into the
    // backing journal document before saving.
    let before_save = engine
        .lock()
        .unwrap()
        .document_text(workspace, journal)
        .unwrap();
    assert!(
        !before_save.contains("photo.txt"),
        "expected attachment in composer draft before saving, got: {before_save}"
    );

    // Wait for the async attachment upload and plugin re-render, then save.
    let mut draft_has_link = false;
    for _ in 0..500 {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            if let Some(node) = window.try_find_by_label("New entry")
                && node.value().is_some_and(|v| v.contains("photo.txt"))
            {
                draft_has_link = true;
            }
        })
        .unwrap();
        if draft_has_link {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    assert!(
        draft_has_link,
        "journal composer draft did not receive photo.txt link"
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-add", cx);
    })
    .unwrap();

    let mut saved = String::new();
    for _ in 0..500 {
        cx.run_until_parked();
        saved = engine
            .lock()
            .unwrap()
            .document_text(workspace, journal)
            .unwrap();
        if saved.contains("photo.txt") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    assert!(
        saved.contains("photo.txt"),
        "saved journal missing attachment: {saved}"
    );
}

/// In a split view, the view shows the plain Markdown as it is typed,
/// before it is saved.
#[gpui_kit::test]
fn a_split_view_shows_the_text_as_it_is_typed(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(plan.into(), window, cx);
        });
        window.render_frame(cx);
        let body = workbench.read(cx).editor().unwrap().read(cx).body().clone();
        body.update(cx, |body, cx| body.set_value("# Typed", window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let text = cx.read(|cx| {
        let workbench = workbench.read(cx);
        let view = workbench.layout().panes()[1].id;
        let preview = workbench.editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        preview.read(cx).text().to_owned()
    });
    assert_eq!(text, "# Typed");
}

/// In a split view, scrolling the plain Markdown scrolls the view as far
/// through the page, and scrolling the view scrolls the plain Markdown.
#[gpui_kit::test]
fn a_split_view_scrolls_in_step(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let text: String = (1..=120)
        .map(|line| format!("Line {line} of a long document.\n\n"))
        .collect();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine.set_document_text(workspace, plan, &text, 3).unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(plan.into(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let parts = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let workbench = workbench.read(cx);
            let panes = workbench.layout().panes();
            let (plain, view) = (panes[0].id, panes[1].id);
            let document = (workspace.into(), plan.into());
            let source = workbench.editing.open[&(plain, document.0, document.1)]
                .rendered
                .clone()
                .unwrap();
            let preview = workbench.editing.open[&(view, document.0, document.1)]
                .rendered
                .clone()
                .unwrap();
            (source, preview)
        })
    };
    let (source, preview) = parts(cx);
    let fractions = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.read(|cx| {
            (
                source.read(cx).scroll_fraction().unwrap(),
                preview.read(cx).scroll_fraction().unwrap(),
            )
        })
    };

    // Halfway down the Source pane.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        source.update(cx, |source, cx| {
            source.set_scroll_fraction(0.5, cx);
            cx.emit(crate::shared::rendered::Scrolled);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let (plain, view) = fractions(cx);
    assert!((plain - 0.5).abs() < 0.02, "{plain}");
    assert!((view - plain).abs() < 0.02, "{plain} {view}");

    // The view, back near the top.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        preview.update(cx, |preview, cx| {
            preview.set_scroll_fraction(0.0, cx);
            cx.emit(crate::shared::rendered::Scrolled);
        });
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let (plain, view) = fractions(cx);
    assert!(view < 0.02, "{view}");
    assert!(plain < 0.02, "{plain}");
}

/// A fenced code block that names its language takes no more room than
/// one that does not, with no label over it, and code is highlighted.
#[gpui_kit::test]
fn code_blocks_are_highlighted_without_a_label_above(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.read(|cx| {
        assert!(gpui_kit::base::TextViewDefaults::global(cx).has_code_block_highlighter())
    });
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let [named, plain] = ["```bash\necho hi\n```\n", "```\necho hi\n```\n"].map(|text| {
        let mut engine = engine.lock().unwrap();
        let document = engine
            .create_document(workspace, "Code", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, document, text, 3)
            .unwrap();
        document
    });
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let height = |cx: &mut TestAppContext, document| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.set_open_mode(OpenMode::View, cx);
                workbench.open_document(document, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find("preview-content").bounds().size.height
        })
        .unwrap()
    };
    let (named, plain) = (height(cx, named.into()), height(cx, plain.into()));
    assert!(plain > gpui_kit::px(20.), "{plain:?}");
    assert_eq!(named, plain);
}
