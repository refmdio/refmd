use super::super::workbench::Workbench;
use super::*;

/// A thread is started on the selected text from the comments in the right
/// sidebar, which marks the text, shows it when the thread is picked, and
/// takes a reply, an edit of one's own comment, resolving, reopening, and a
/// deletion.
#[gpui_kit::test]
fn comments_on_selected_text_from_the_sidebar(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "First line\nShip the client", 3)
            .unwrap();
        plan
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
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click("toggle-comments", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // "Ship" selected, a thread is started on it from the sidebar.
    let editor = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.reveal(11..15, window, cx));
        window.render_frame(cx);
        window.click("add-comment", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Which release?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let view = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    let threads = cx.read(|cx| view.read(cx).threads().to_vec());
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].comments[0].text, "Which release?");
    assert_eq!(threads[0].range, Some(11..15));
    assert!(threads[0].comments[0].mine);
    // The text is marked.
    cx.read(|cx| assert_eq!(editor.read(cx).comment_ranges(cx), vec![11..15_usize]));

    // Picked elsewhere, the text shows selected again.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.reveal(0..5, window, cx));
        window.render_frame(cx);
        window.click(("show-thread", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(editor.read(cx).selected_chars(cx), Some(11..15));
        assert_eq!(view.read(cx).active(), Some(threads[0].thread));
    });

    // A reply, then an edit of the first comment.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("reply-to", 0usize), cx);
        window.render_frame(cx);
        window.input("1.0", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        choose_from_menu(
            window,
            ("comment-actions", 0usize).into(),
            &crate::i18n::tr("comments.edit"),
            cx,
        );
        window.render_frame(cx);
        window.press("ctrl-a", cx);
        window.input("Which release, 1.0?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads[0].comments[1].text, "1.0");
    assert_eq!(threads[0].comments[0].text, "Which release, 1.0?");
    assert!(threads[0].comments[0].edited.is_some());

    // Resolved, the thread folds away and its text is no longer marked.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("resolve", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(engine.lock().unwrap().comments(workspace, plan).unwrap()[0].resolved);
    cx.read(|cx| assert!(editor.read(cx).comment_ranges(cx).is_empty()));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("toggle-resolved", cx);
        window.render_frame(cx);
        window.click(("resolve", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!engine.lock().unwrap().comments(workspace, plan).unwrap()[0].resolved);

    // Deleting one's own comment asks first.
    cx.update_window(handle, |_, window, cx| {
        choose_from_menu(
            window,
            ("comment-actions", 1usize).into(),
            &crate::i18n::tr("common.delete"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    let deleted = |engine: &Arc<Mutex<Engine>>| {
        engine.lock().unwrap().comments(workspace, plan).unwrap()[0].comments[1].deleted
    };
    assert!(!deleted(&engine));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(deleted(&engine));
}

/// The shortcut and the editor's context menu start a thread on the
/// selection; the view of a split view marks the commented text too.
#[gpui_kit::test]
fn comments_start_from_the_keyboard_and_mark_the_view(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Goals: ship the client", 3)
            .unwrap();
        engine
            .post_comment(workspace, plan, None, Some(7..11), "Which release?", 4)
            .unwrap();
        plan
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
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.show_comments(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    // The view beside the plain Markdown marks "ship".
    let marks = cx.read(|cx| {
        let workbench = workbench.read(cx);
        let view = workbench.layout().panes()[1].id;
        let preview = workbench.editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        preview.read(cx).marks().to_vec()
    });
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].range, 7..11);

    // The shortcut starts a thread on the selection.
    let editor = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.reveal(15..21, window, cx);
            editor.body().update(cx, |body, cx| body.focus(window, cx));
        });
        window.render_frame(cx);
        window.press("ctrl-alt-m", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("comment-composer").is_some());
        window.input("Desktop or web?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].range, Some(15..21));

    // Pressing the sidebar's button keeps the text selected in the view,
    // which the thread is then on.
    cx.update_window(handle, |_, window, cx| {
        let view = workbench.read(cx).layout().panes()[1].id;
        let preview = workbench.read(cx).editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        workbench.update(cx, |workbench, cx| workbench.focus_pane(view, window, cx));
        preview.update(cx, |preview, cx| {
            preview.select_all(window, cx);
        });
        window.render_frame(cx);
        window.click("add-comment", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let comments = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    cx.read(|cx| assert_eq!(comments.read(cx).composing(), Some(Some(0..22))));

    // So does the context menu's item, by its action.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.reveal(0..5, window, cx);
            editor.body().update(cx, |body, cx| body.focus(window, cx));
        });
        window.dispatch_action(Box::new(crate::shared::comments_host::AddComment), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("comment-composer").is_some());
    })
    .unwrap();
}

/// Typing `@` in a comment suggests the members by name and address; the
/// chosen one's mention goes in.
#[gpui_kit::test]
fn a_comment_suggests_members_to_mention(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let bob = shared.engine();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&bob);
    learn(&alice, &bob);
    let workspace = {
        let mut engine = alice.lock().unwrap();
        engine.remember_member_email(b, "bob@example.com").unwrap();
        engine.create_workspace("Team", 2).unwrap()
    };
    shared.sync(&alice);
    let plan = {
        let mut engine = alice.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Ship the client", 3)
            .unwrap();
        let editor = engine
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let log = engine.account_log(&b).unwrap().clone();
        engine.add_member(workspace, &log, editor, 3).unwrap();
        plan
    };
    shared.sync(&alice);

    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.select_workspace(workspace.into(), cx);
            workbench.open_document(plan.into(), window, cx);
            workbench.add_comment(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Can @bo", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("check?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = alice.lock().unwrap().comments(workspace, plan).unwrap();
    // Escape closes the suggestions, then the box.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.add_comment(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("@", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let comments = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    for open in [true, false] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(comments.read(cx).composing().is_some(), open));
    }

    // The address after `@`, which tells them (engine notifications tests;
    // the test server's clock would refuse a notice of this clock's time).
    assert_eq!(threads[0].comments[0].text, "Can @bob@example.com check?");
}

/// In rendered editing, the text a comment is on is marked, and a thread is
/// started on the text selected in the block being edited.
#[gpui_kit::test]
fn comments_work_in_rendered_editing(cx: &mut TestAppContext) {
    use crate::shared::layout::Mode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Goals\n\nShip the client", 3)
            .unwrap();
        engine
            .post_comment(workspace, plan, None, Some(7..11), "Which release?", 4)
            .unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    // The comments are read in plain Markdown; switched to rendered editing,
    // the tab marks them there too.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx);
            workbench.show_comments(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_mode(Mode::Rendered, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    cx.read(|cx| {
        let marks = rendered.read(cx).marks();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].range, 7..11);
    });
    // "client" selected in the second block, edited.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| input.set_selected_range(9..15, cx));
        workbench.update(cx, |workbench, cx| workbench.add_comment(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Desktop or web?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].range, Some(16..22));
}
