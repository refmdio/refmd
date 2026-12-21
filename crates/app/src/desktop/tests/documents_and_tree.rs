use super::super::workbench::Workbench;
use super::*;

#[gpui_kit::test]
fn moves_trashes_restores_and_purges_documents(cx: &mut TestAppContext) {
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
        (folder, plan)
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    let parent = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .documents()
                .iter()
                .find(|document| document.resource == crate::shared::ItemId::from(plan))
                .and_then(|document| document.parent)
        })
    };

    // Move the open document into the folder.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("tree.move_menu"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("move-target", 1usize)).label(),
            Some("Projects")
        );
        window.click(("move-target", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(parent(cx), Some(crate::shared::ItemId::from(folder)));

    // Rename the folder from its view.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(folder), window, cx)
        });
        window.render_frame(cx);
        window.click("folder-name", cx);
        window.press("ctrl-a", cx);
        window.input("Archive", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .documents()
            .iter()
            .any(|document| document.title == "Archive")
    }));

    // Trash the folder: the document beneath it goes with it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("trash-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).documents().is_empty()));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("tree.trash"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("restore-document", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(parent(cx), Some(crate::shared::ItemId::from(folder)));

    // Trash the document and delete it permanently after confirmation.
    cx.update_window(handle, |_, window, cx| {
        gpui_kit::component::WindowExt::close_dialog(window, cx);
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("tree.move_to_trash"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    // Its tab closes with it.
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .editing
            .layout
            .tabs()
            .iter()
            .all(|(_, _, tab)| {
                tab.document().map(|(_, resource)| resource)
                    != Some(crate::shared::ItemId::from(plan))
            })
    }));
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.show_trash(window, cx));
        window.render_frame(cx);
        window.click(("purge-document", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let events: Vec<String> = engine
        .lock()
        .unwrap()
        .pending_requests()
        .unwrap()
        .into_iter()
        .map(|request| request.event)
        .collect();
    assert_eq!(events.last().map(String::as_str), Some("purge"));
}

#[gpui_kit::test]
fn shares_a_document_by_link_and_revokes_it(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;
    use refmd_protocol::keys::ShareLinkUrl;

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
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click("share-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Publishing needs the server, which this test has none of.
        assert!(window.try_find("publish-document").is_none());
        window.click(("share-level-option", 2usize), cx);
        window.click("create-link", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).share_panel().unwrap().clone());
    let links = cx.read(|cx| panel.read(cx).links().to_vec());
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].level, crate::shared::manage::ShareLevel::Edit);
    // The link is on the clipboard, with its secret in the fragment.
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    let parsed = ShareLinkUrl::parse(&copied).unwrap();
    assert_eq!(parsed.host, "refmd.test");
    assert_eq!(parsed.link, refmd_engine::Id::from(links[0].link));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("revoke-link", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Revoking asks first.
    assert_eq!(cx.read(|cx| panel.read(cx).links().len()), 1);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| panel.read(cx).links().is_empty()));
    assert!(
        engine
            .lock()
            .unwrap()
            .share_links(workspace)
            .unwrap()
            .is_empty()
    );
}

#[gpui_kit::test]
fn shows_and_restores_a_past_version(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let shared = Shared::new();
    let desktop = shared.engine();
    let created = desktop.lock().unwrap().create_account(1).unwrap();
    shared.sync(&desktop);
    let workspace = desktop
        .lock()
        .unwrap()
        .create_workspace("Notes", 2)
        .unwrap();
    shared.sync(&desktop);
    let plan = {
        let mut engine = desktop.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "First draft", 3)
            .unwrap();
        plan
    };
    shared.sync(&desktop);
    let first = desktop
        .lock()
        .unwrap()
        .document_versions(workspace, plan)
        .unwrap()[0];
    // A later edit from another device of the account: a version of its own.
    let laptop = shared.engine();
    laptop
        .lock()
        .unwrap()
        .prepare_device(created.account)
        .unwrap();
    shared.sync(&laptop);
    laptop
        .lock()
        .unwrap()
        .restore_with_recovery_key(&created.recovery_key, 4)
        .unwrap();
    shared.sync(&laptop);
    shared.sync(&laptop);
    laptop
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, "Rewritten", 5)
        .unwrap();
    shared.sync(&laptop);
    shared.sync(&desktop);
    let engine = desktop.clone();
    let backend = Rc::new(shared.backend(&desktop));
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
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("history.menu"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).history_panel().unwrap().clone());
    let index = cx.read(|cx| {
        panel
            .read(cx)
            .versions()
            .iter()
            .position(|version| (version.peer, version.counter) == (first.peer, first.counter))
            .unwrap()
    });
    // Clicking the latest version immediately shows the diff against the previous version.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("version", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::Changes
        );
        assert_eq!(panel.shown_text(), Some("Rewritten"));
        let diff = panel
            .shown_diff()
            .expect("diff computed against predecessor");
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
    });
    // Clicking the earliest version shows its initial lines as additions, and
    // switching to compare against current computes the diff from latest.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("version", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).shown_text().map(str::to_owned))
            .as_deref(),
        Some("First draft")
    );
    cx.read(|cx| {
        let diff = panel
            .read(cx)
            .shown_diff()
            .expect("initial version diff computed");
        assert_eq!(diff.removed, 0);
        assert_eq!(diff.added, 1);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("history-mode-current", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::VsCurrent
        );
        let diff = panel.shown_diff().expect("diff against current computed");
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("history-mode-full", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::Full
        );
        assert!(panel.shown_diff().is_none());
        assert_eq!(panel.shown_text(), Some("First draft"));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("restore-version", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .document_text(workspace, plan)
            .unwrap(),
        "First draft"
    );
    let shown = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .body()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(shown, "First draft");
}

#[gpui_kit::test]
fn shows_a_mention_and_opens_its_document(cx: &mut TestAppContext) {
    use refmd_engine::NotificationKind;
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
    alice
        .lock()
        .unwrap()
        .post_comment(
            workspace,
            plan,
            None,
            None,
            "@bob@example.com please review",
            4,
        )
        .unwrap();
    shared.sync(&alice);
    shared.sync(&bob);
    shared.sync(&bob);

    let backend = Rc::new(shared.backend(&bob));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 1);
    let panel = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            workbench.update(cx, |workbench, cx| workbench.open_notifications(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let (index, text) = cx.read(|cx| {
        let panel = panel.read(cx);
        let index = panel
            .items()
            .iter()
            .position(|item| item.kind == "mention")
            .unwrap();
        (index, panel.describe(&panel.items()[index]))
    });
    assert!(text.ends_with("mentioned you in Plan"), "{text}");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("open-notification", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let opened = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .map(|editor| editor.read(cx).resource())
    });
    assert_eq!(opened, Some(crate::shared::ItemId::from(plan)));
    assert!(cx.read(|cx| workbench.read(cx).comments_shown()));
    assert!(
        bob.lock()
            .unwrap()
            .notifications()
            .unwrap()
            .iter()
            .any(|item| item.kind == NotificationKind::Mention && item.read)
    );
}

/// A document is renamed in place from its row's menu in the tree: Escape
/// keeps the old name and Enter the new one, which its tab shows; the menu
/// also moves it to the trash.
#[gpui_kit::test]
fn renames_and_trashes_from_the_trees_menu(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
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
            workbench.open_document(plan.into(), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    // Chooses `label` from the menu of the tree's row titled `row`.
    let choose = |cx: &mut TestAppContext, row: &str, label: &str| {
        cx.update_window(handle, |_, window, cx| {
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
            window.render_frame(cx);
            let item = window
                .find_all_by_label(label)
                .into_iter()
                .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
                .expect("the menu item")
                .bounds()
                .center();
            window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
            window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let title = || {
        engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .find(|document| document.resource == plan)
            .map(|document| document.title)
    };
    let rename = crate::i18n::tr("tree.rename_menu");

    choose(cx, "Plan", &rename);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Roadmap", cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(title().as_deref(), Some("Plan"), "Escape keeps the name");

    choose(cx, "Plan", &rename);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Roadmap", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(title().as_deref(), Some("Roadmap"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find_all_by_role(gpui_kit::Role::Tab)
                .iter()
                .any(|tab| tab.label() == Some("Roadmap"))
        );
    })
    .unwrap();

    // From the keyboard: the row the tree's cursor is on, with Shift+F10.
    cx.update_window(handle, |_, window, cx| {
        let focus = workbench.read(cx).document_tree.read(cx).focus.clone();
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("shift-f10", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find_all_by_label(&rename)
                .iter()
                .any(|item| item.role() == Some(gpui_kit::Role::MenuItem)),
            "Shift+F10 opens the row's menu"
        );
        window.press("escape", cx);
    })
    .unwrap();

    choose(cx, "Roadmap", &crate::i18n::tr("tree.move_to_trash"));
    assert!(cx.read(|cx| workbench.read(cx).documents().is_empty()));
}

/// A document dragged onto a folder of the tree moves into it, and one
/// dragged onto a pane opens there.
#[gpui_kit::test]
fn documents_dragged_in_the_tree_move_and_open(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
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
        (folder, plan)
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let row = |window: &mut gpui_kit::Window, title: &str| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some(title))
            .expect("the row")
            .bounds()
            .center()
    };
    let drag = |window: &mut gpui_kit::Window,
                from: gpui_kit::Point<gpui_kit::Pixels>,
                to: gpui_kit::Point<gpui_kit::Pixels>,
                cx: &mut gpui_kit::App| {
        let left = gpui_kit::MouseButton::Left;
        window.pointer_down(from, left, cx);
        window.pointer_move(
            from + gpui_kit::point(gpui_kit::px(8.), gpui_kit::px(2.)),
            Some(left),
            cx,
        );
        window.pointer_move(to, Some(left), cx);
        window.pointer_move(to, Some(left), cx);
        window.pointer_up(to, left, cx);
    };

    // Into the pane: the document opens there.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = row(window, "Plan");
        let body = window
            .find(gpui_kit::ElementId::NamedInteger("pane-drop".into(), 1))
            .bounds()
            .center();
        drag(window, from, body, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench
            .read(cx)
            .editor()
            .map(|editor| editor.read(cx).resource())),
        Some(crate::shared::ItemId::from(plan))
    );

    // Onto the folder: it moves into it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let (from, to) = (row(window, "Plan"), row(window, "Projects"));
        drag(window, from, to, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let parent = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|document| document.resource == plan)
        .and_then(|document| document.parent);
    assert_eq!(parent, Some(folder));
}
