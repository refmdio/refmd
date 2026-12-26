use super::*;

#[gpui_kit::test]
fn tabs_split_move_close_and_return_after_a_restart(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
        // Opening a document again shows its tab.
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(
            wb.layout().active_tab().unwrap().document(),
            Some((WORKSPACE, ALPHA))
        );
        // The workbench's open document is the focused tab's.
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
    });

    // The default shortcut splits the pane, showing the same document.
    press(cx, handle, "ctrl-\\");
    assert_eq!(
        panes(cx, &workbench),
        [vec!["Alpha", "Beta"], vec!["Alpha"]]
    );
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_in_new_tab(BETA, window, cx);
        wb.run_command(Command::PreviousTab, window, cx);
        wb.set_mode(Mode::Rendered, window, cx);
        wb.run_command(Command::FocusPreviousPane, window, cx);
        wb.run_command(Command::MoveTabToNextPane, window, cx);
    });
    // Alpha was open in the second pane already; the first keeps Beta.
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.split(Axis::Column, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    assert_eq!(panes(cx, &workbench).len(), 3);

    // Closing every tab of a pane closes the pane.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::CloseTab, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    let saved = cx.read(|cx| workbench.read(cx).layout().to_json());
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(backend.settings.borrow().get("layout"), Some(&saved));

    // A new workbench, as after a restart, shows the same panes, tabs, and
    // modes.
    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
    let _senders = backend.reset_streams();
    let (handle, restored) = open(cx, &backend);
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(panes(cx, &restored), [vec!["Beta"], vec!["Alpha", "Beta"]]);
    cx.read(|cx| {
        let wb = restored.read(cx);
        assert_eq!(wb.layout().to_json(), saved);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
        assert!(wb.active_tab().unwrap().rendered.is_some());
        assert_eq!(wb.editing.open_count(), 3);
    });
}

#[gpui_kit::test]
fn the_palette_runs_commands_and_shortcuts_can_be_changed(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });

    // The palette finds a command by scattered letters and runs it.
    press(cx, handle, "ctrl-p");
    cx.update_window(handle, |_, window, cx| {
        window.input("splt rght", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench).len(), 2);

    // Shortcuts need a modifier; a shortcut in use moves only on request.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::KeyboardShortcuts, window, cx)
    });
    let view = cx.read(|cx| {
        workbench
            .read(cx)
            .editing
            .shortcuts
            .as_ref()
            .and_then(|view| view.upgrade())
            .unwrap()
    });
    cx.update(|cx| view.update(cx, |view, cx| view.start_recording(Command::SplitDown, cx)));
    press(cx, handle, "j");
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(view.is_recording());
        assert!(view.message().unwrap().contains("Ctrl, Alt, or Cmd"));
    });
    press(cx, handle, "ctrl-n");
    cx.read(|cx| {
        let message = view.read(cx).message().unwrap().to_string();
        assert!(message.ends_with("is used by New document."), "{message}");
    });
    cx.update(|cx| view.update(cx, |view, cx| view.replace(cx)));
    cx.run_until_parked();
    let shortcut = parse("ctrl-n").unwrap();
    cx.read(|cx| {
        let keymap = &workbench.read(cx).editing.keymap;
        assert_eq!(keymap.command_for(&shortcut), Some(Command::SplitDown));
        assert_eq!(keymap.shortcut(Command::NewDocument), None);
    });
    assert!(backend.settings.borrow()["keymap"].contains("split_down"));

    // The changed shortcut acts in the workbench at once.
    act(cx, handle, &workbench, |wb, window, cx| {
        window.close_dialog(cx);
        window.focus(&wb.focus, cx);
    });
    let documents = backend.documents.borrow()[&WORKSPACE].len();
    press(cx, handle, "ctrl-n");
    assert_eq!(panes(cx, &workbench).len(), 3);
    assert_eq!(backend.documents.borrow()[&WORKSPACE].len(), documents);
}

/// The new tab button opens an empty tab that offers to create a document
/// or go to one; the document opened next shows in it.
#[gpui_kit::test]
fn the_new_tab_button_opens_an_empty_tab(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("new-tab", 1u64), cx);
        window.render_frame(cx);
        assert!(window.find("empty-go-to").visible());
        assert!(window.try_find("document-editor").is_none());
    })
    .unwrap();
    assert_eq!(panes(cx, &workbench), [["Alpha", ""]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
}

/// Closing the last tab leaves a new tab, as a browser's window does, whose
/// first command, New document, has focus.
#[gpui_kit::test]
fn closing_the_last_tab_leaves_a_new_tab(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [["Alpha"]]);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::CloseTab, window, cx)
    });
    assert_eq!(panes(cx, &workbench), [[""]]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("empty-new-note").focused(), Some(true));
    })
    .unwrap();
}

/// A tab dragged before another moves there; dragged near the edge of a
/// pane it opens in a new pane on that side; a document dragged from the
/// file tree onto a pane's tabs opens there.
#[gpui_kit::test]
fn tabs_and_documents_go_where_they_are_dragged(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, point, px};
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
    });
    assert_eq!(panes(cx, &workbench), [["Alpha", "Beta"]]);
    let tab = |pane: u64, index: u64| ElementId::NamedInteger(format!("tab-{pane}").into(), index);

    // Beta before Alpha.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(1, 1)).bounds().center();
        let alpha = window.find(tab(1, 0)).bounds();
        drag(
            window,
            from,
            point(alpha.left() + px(6.), alpha.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);

    // Alpha to the right edge of the pane: a new pane on the right.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(1, 1)).bounds().center();
        let body = window
            .find(ElementId::NamedInteger("pane-drop".into(), 1))
            .bounds();
        drag(
            window,
            from,
            point(body.right() - px(10.), body.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha"]]);
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.editor().unwrap().read(cx).resource(), ALPHA);
        assert_eq!(wb.drop_target(), None);
    });

    // Alpha back among the first pane's tabs, after Beta; its pane closes.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = window.find(tab(2, 0)).bounds().center();
        let beta = window.find(tab(1, 0)).bounds();
        drag(
            window,
            from,
            point(beta.right() - px(6.), beta.center().y),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);
}

/// A tab's menu moves it as dragging does, for those who do not drag
/// (WCAG 2.5.7).
#[gpui_kit::test]
fn a_tabs_menu_moves_it_without_dragging(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    use gpui_kit::{ElementId, MouseButton};
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.open_in_new_tab(BETA, window, cx);
    });
    let choose = |cx: &mut TestAppContext, index: u64, label: &str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let tab = window
                .find(ElementId::NamedInteger("tab-1".into(), index))
                .bounds()
                .center();
            window.pointer_down(tab, MouseButton::Right, cx);
            window.pointer_up(tab, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let item = window
                .find_all_by_label(label)
                .into_iter()
                .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
                .expect("the menu item")
                .bounds()
                .center();
            window.pointer_down(item, MouseButton::Left, cx);
            window.pointer_up(item, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    choose(cx, 0, &crate::i18n::tr("tabs.move_right"));
    assert_eq!(panes(cx, &workbench), [["Beta", "Alpha"]]);
    choose(cx, 1, &crate::i18n::tr("command.split_right"));
    assert_eq!(panes(cx, &workbench), [vec!["Beta"], vec!["Alpha"]]);
}

/// A document dragged from the file tree into the text of the document a
/// pane edits is linked where it is dropped, in the source and in a
/// rendered block.
#[gpui_kit::test]
fn a_document_dropped_in_the_text_is_linked_there(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
    });
    let beta_row = |window: &mut gpui_kit::Window| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some("Beta"))
            .expect("the row")
            .bounds()
            .center()
    };
    // Onto the start of the source's first line.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = beta_row(window);
        let text = window
            .find_by_label(&crate::i18n::tr("editor.text"))
            .bounds();
        let to = gpui_kit::point(
            text.left() + gpui_kit::px(4.),
            text.top() + gpui_kit::px(8.),
        );
        drag(window, from, to, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let text = backend.text_by_resource(ALPHA);
    assert!(text.starts_with("[Beta]("), "{text}");
    assert!(
        text.ends_with("# Alpha\n\nFirst paragraph\n\n- one\n- two"),
        "{text}"
    );

    // Onto a rendered block: at its end.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = beta_row(window);
        let block = window
            .find(gpui_kit::ElementId::NamedInteger(
                "rendered-block".into(),
                2,
            ))
            .bounds()
            .center();
        drag(window, from, block, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let text = backend.text_by_resource(ALPHA);
    assert!(text.contains("First paragraph[Beta]("), "{text}");
}

/// With documents opening as a split view, a document shows as plain
/// Markdown with the view in a pane to its right, which follows the
/// documents the plain pane shows; a document
/// chosen in the view opens in the plain pane. Shown otherwise, the view
/// stops following, and the next document opened gets a new view.
#[gpui_kit::test]
fn a_split_view_shows_plain_markdown_and_the_view_that_follows_it(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Split, cx);
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(
        backend
            .settings
            .borrow()
            .get("open_mode")
            .map(String::as_str),
        Some("split")
    );
    let modes = |cx: &TestAppContext| {
        cx.read(|cx| {
            let wb = workbench.read(cx);
            wb.layout()
                .panes()
                .iter()
                .map(|pane| pane.active_tab().map(|tab| (tab.mode, tab.document())))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
            Some((Mode::Preview, Some((WORKSPACE, ALPHA)))),
        ]
    );
    // Focus stays on the plain Markdown.
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Source)));

    // Another document shows in both; chosen in the view, it opens in the
    // plain pane.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx);
    });
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, BETA)))),
            Some((Mode::Preview, Some((WORKSPACE, BETA)))),
        ]
    );
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::FocusNextPane, window, cx);
        wb.open_document(ALPHA, window, cx);
    });
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
            Some((Mode::Preview, Some((WORKSPACE, ALPHA)))),
        ]
    );
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.layout().focused, wb.layout().panes()[0].id);
    });

    // The pairing is kept with the layout.
    let restored = cx.read(|cx| {
        crate::shared::layout::Layout::from_json(&workbench.read(cx).layout().to_json()).unwrap()
    });
    assert_eq!(restored.pairs().len(), 1);

    // The view shown as plain Markdown no longer follows.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::FocusNextPane, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        wb.run_command(Command::FocusPreviousPane, window, cx);
        wb.open_document(BETA, window, cx);
    });
    // The next document shows with a new view beside its pane, and the old
    // view keeps its document.
    assert_eq!(
        modes(cx),
        [
            Some((Mode::Source, Some((WORKSPACE, BETA)))),
            Some((Mode::Preview, Some((WORKSPACE, BETA)))),
            Some((Mode::Source, Some((WORKSPACE, ALPHA)))),
        ]
    );
}

#[gpui_kit::test]
fn split_view_toggles_unlinks_and_drops_independently(cx: &mut TestAppContext) {
    use crate::shared::dragging::{DraggedItem, DropTarget};
    use crate::shared::layout::OpenMode;
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Split, cx);
        wb.open_document(ALPHA, window, cx);
    });
    let (leader, follower) = cx.read(|cx| {
        let panes = workbench.read(cx).layout().panes();
        assert_eq!(panes.len(), 2);
        (panes[0].id, panes[1].id)
    });

    // Dropping another document onto the linked follower pane unlinks it and
    // leaves the leader pane untouched (and does not spawn a third pane).
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.drag_over(
            DropTarget::Pane {
                pane: follower,
                side: None,
            },
            true,
            cx,
        );
        wb.drop_item(
            &DraggedItem {
                resource: BETA,
                title: "Beta".into(),
                folder: false,
            },
            window,
            cx,
        );
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let panes = wb.layout().panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(
            panes[0]
                .active_tab()
                .and_then(crate::shared::layout::Tab::document),
            Some((WORKSPACE, ALPHA))
        );
        assert_eq!(
            panes[1]
                .active_tab()
                .and_then(crate::shared::layout::Tab::document),
            Some((WORKSPACE, BETA))
        );
        assert!(wb.layout().leader_of(follower).is_none());
    });

    // Re-opening split view on the leader pane shows the unlink button on the
    // follower, and running SplitView again toggles the follower closed.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.focus_pane(leader, window, cx);
        wb.run_command(Command::SplitView, window, cx);
    });
    let new_follower = cx.read(|cx| workbench.read(cx).layout().follower_of(leader).unwrap());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find(ElementId::NamedInteger(
                    "unlink-pane".into(),
                    u64::from(new_follower.0)
                ))
                .visible()
        );
    })
    .unwrap();
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::SplitView, window, cx);
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.layout().follower_of(leader).is_none());
        assert!(wb.layout().pane(new_follower).is_none());
    });
}

/// How documents open is chosen in the settings' Editor page, and kept.
#[gpui_kit::test]
fn the_open_mode_is_chosen_in_the_settings(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("settings.editor"), cx);
        crate::shared::choose_menu_item(
            window,
            "open-mode",
            &crate::i18n::tr("tabs.split_view"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            workbench.read(cx).editing.open_mode,
            crate::shared::layout::OpenMode::Split
        )
    });
    assert_eq!(
        backend
            .settings
            .borrow()
            .get("open_mode")
            .map(String::as_str),
        Some("split")
    );
}

/// Plain Markdown hides line numbers in single Source view and shows them in
/// Split view, with a transparent gutter background in every theme.
#[gpui_kit::test]
fn plain_markdown_has_line_numbers(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::shared::code_colors::keep);
    for mode in [
        gpui_kit::component::ThemeMode::Light,
        gpui_kit::component::ThemeMode::Dark,
    ] {
        cx.update(|cx| gpui_kit::component::Theme::change(mode, None, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let theme = gpui_kit::component::Theme::global(cx);
            let gutter = theme.highlight_theme.style.editor_gutter_background;
            assert_eq!(gutter.map(|color| color.a), Some(0.));
        });
    }
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
    });
    // Single Source view: no line-number gutter.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("source-line-gutter".into(), 1))
                .is_none(),
            "expected no gutter in single Source view"
        );
    })
    .unwrap();
    // Split view: line-number gutter is shown.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.split_view(window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("source-line-gutter".into(), 1))
                .is_some(),
            "expected gutter in Split view"
        );
    })
    .unwrap();
}

/// How documents open applies to a document opened anew: one the pane has
/// a tab of shows as it was left when it is opened again, as from the
/// file tree or a link.
#[gpui_kit::test]
fn a_document_open_already_keeps_how_it_shows(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(OpenMode::Plain, cx);
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
        wb.new_tab(window, cx);
        wb.open_document(BETA, window, cx);
    });
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Source)));
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
    });
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(
            wb.layout().active_tab().and_then(|tab| tab.document()),
            Some((WORKSPACE, ALPHA))
        );
        assert_eq!(wb.mode(), Some(Mode::Preview), "ALPHA shows as it was left");
        assert_eq!(wb.layout().focused_pane().tabs.len(), 2);
    });
}
