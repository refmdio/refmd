use super::super::workbench::Workbench;
use super::*;

/// After a dialog opened from a menu closes, the focus it had nowhere to
/// return to comes back to the workbench, so that shortcuts keep working.
#[gpui_kit::test]
fn shortcuts_work_after_a_dialog_from_a_menu_closes(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let document = engine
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
            workbench.open_document(crate::shared::ItemId::from(document), window, cx)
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
        assert!(window.has_active_dialog(cx));
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
        window.press("ctrl-p", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert!(window.has_active_dialog(cx), "the palette did not open");
    })
    .unwrap();
}

/// The settings raise the theme's colors only while a protected page, such
/// as the account's, is shown, so that the appearance page shows a theme as
/// it is.
#[gpui_kit::test]
fn only_protected_settings_pages_raise_the_theme(cx: &mut TestAppContext) {
    use crate::shared::theme_parts::ProtectedShown;

    init(cx);
    let (backend, _engine) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let settings = cx
        .update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.open_settings(Some("appearance"), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.read(ProtectedShown::active), "the appearance page");
    cx.update(|cx| settings.update(cx, |settings, cx| settings.select("account", cx)));
    cx.run_until_parked();
    assert!(cx.read(ProtectedShown::active), "the account page");
    // The account page is protected as a whole: its pane, beside the list of
    // pages and as tall as it, holds the heading, so that no box of other
    // colors shows within the page.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let pane = window.find("protected-page").bounds();
        let list = window.find("settings-pages").bounds();
        assert_eq!(pane.left(), list.right());
        assert_eq!((pane.top(), pane.bottom()), (list.top(), list.bottom()));
        let heading = window.find("settings-heading");
        assert!(
            heading
                .path()
                .contains(&gpui_kit::ElementId::from("protected-page"))
        );
    })
    .unwrap();
    cx.update(|cx| settings.update(cx, |settings, cx| settings.select("appearance", cx)));
    cx.run_until_parked();
    assert!(
        !cx.read(ProtectedShown::active),
        "back on the appearance page"
    );
}

/// The ribbon shows at the window's left edge with the left sidebar's
/// toggle at its top; hidden in the appearance settings, the toggle returns
/// to the sidebar's header.
#[gpui_kit::test]
fn the_ribbon_holds_the_sidebar_toggle_until_hidden(cx: &mut TestAppContext) {
    use crate::shared::appearance::Appearance;

    init(cx);
    let (backend, _engine) = local_backend();
    let (handle, _workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let in_ribbon = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("ribbon").map(|_| {
                window
                    .find("toggle-left-sidebar")
                    .path()
                    .iter()
                    .any(|id| *id == gpui_kit::ElementId::from("ribbon"))
            })
        })
        .unwrap()
    };
    assert_eq!(in_ribbon(cx), Some(true), "shown, holding the toggle");
    cx.update(|cx| Appearance::set_show_ribbon(false, cx));
    cx.run_until_parked();
    assert_eq!(in_ribbon(cx), None, "hidden");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("toggle-left-sidebar").visible());
    })
    .unwrap();
}

/// Enter in a field of the settings acts on the field and leaves the
/// dialog open: a theme address that cannot be used is refused there.
#[gpui_kit::test]
fn enter_in_a_settings_field_keeps_the_dialog_open(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_settings(Some("appearance"), window, cx);
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "theme-install",
            &crate::i18n::tr("install.from_address"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("ftp://example.com/theme", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(gpui_kit::component::WindowExt::has_active_dialog(
            window, cx
        ));
        assert!(window.try_find("theme-address-error").is_some());
    })
    .unwrap();
}

/// The pane's header says which folders the document is in; its title is
/// the tab's alone.
#[gpui_kit::test]
fn the_title_is_in_the_tab_and_the_folders_in_the_header(cx: &mut TestAppContext) {
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
            .unwrap()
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
            workbench.open_document(plan.into(), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::TestQueryExt as _;
        window.render_frame(cx);
        let pane = workbench.read(cx).layout().panes()[0].id;
        let location = window.find(gpui_kit::ElementId::NamedInteger(
            "location".into(),
            u64::from(pane.0),
        ));
        assert_eq!(location.label(), Some("Projects"));
        // "Plan" is named by its tab, and by the document's title field.
        let named: Vec<_> = window
            .find_all_by_label("Plan")
            .into_iter()
            .filter(|element| element.role() == Some(gpui_kit::Role::Tab))
            .collect();
        assert_eq!(named.len(), 1);
    })
    .unwrap();
}

/// Switching workspaces closes the previous workspace's open documents,
/// overlays, and sidebar details so nothing leaks across workspaces, while
/// remembering each workspace's tab layout when switching back.
#[gpui_kit::test]
fn switching_workspace_isolates_open_state_and_restores_per_workspace_tabs(
    cx: &mut TestAppContext,
) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws_a, doc_a, ws_b, doc_b) = {
        let mut eng = engine.lock().unwrap();
        let ws_a = eng.create_workspace("Alpha", 2).unwrap();
        let doc_a = eng
            .create_document(ws_a, "Alpha Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        let ws_b = eng.create_workspace("Beta", 4).unwrap();
        let doc_b = eng
            .create_document(ws_b, "Beta Note", KIND_MARKDOWN, None, 5)
            .unwrap();
        (ws_a, doc_a, ws_b, doc_b)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Open Alpha's document, right sidebar details/comments, and share popover.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_a.into(), window, cx);
            wb.show_comments(window, cx);
            wb.open_share((ws_a.into(), doc_a.into()), cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.editor().is_some());
        assert!(wb.shell.share_open);
        assert!(wb.comments_view().is_some());
    });

    // Switch to Beta: nothing from Alpha remains open; Beta starts clean.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_b.into()));
        assert!(wb.editor().is_none(), "Alpha's editor must be closed");
        assert!(
            wb.layout().is_empty(),
            "Beta has no remembered tabs yet and should show a clean empty tab"
        );
        assert!(!wb.shell.share_open, "Alpha's share popover must close");
        assert!(wb.shell.sharing.is_none());
        assert!(wb.shell.details.is_none());
        assert!(wb.comments_view().is_none());
        assert!(wb.saved_workspace_layout(ws_a.into()).is_some());
    });

    // Open Beta's document, then switch back to Alpha: Alpha's tab returns,
    // and Beta's document is no longer open.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_a.into()));
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws_a.into(), doc_a.into()))
        );
        assert!(wb.editor().is_some());
        assert!(wb.saved_workspace_layout(ws_b.into()).is_some());
    });
}

/// Opening documents from the sidebar file tree or search results opens a new
/// tab (or focuses the document's existing tab without duplicating), while
/// following an in-document link navigates within the active tab.
#[gpui_kit::test]
fn opening_from_sidebar_uses_new_tab_and_focuses_existing_tab(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws, doc_a, doc_b, doc_c) = {
        let mut eng = engine.lock().unwrap();
        let ws = eng.create_workspace("Notes", 2).unwrap();
        let doc_a = eng
            .create_document(ws, "Alpha", KIND_MARKDOWN, None, 3)
            .unwrap();
        let doc_b = eng
            .create_document(ws, "Beta", KIND_MARKDOWN, None, 4)
            .unwrap();
        let doc_c = eng
            .create_document(ws, "Gamma", KIND_MARKDOWN, None, 5)
            .unwrap();
        (ws, doc_a, doc_b, doc_c)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Clicking Alpha from the sidebar reuses the initial blank tab.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(tabs, vec![(ws.into(), doc_a.into())]);
    });

    // Clicking Beta from the sidebar opens a second tab instead of replacing Alpha.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_a.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_b.into()))
        );
    });

    // Clicking Alpha again focuses Alpha's existing tab without duplicating.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_a.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_a.into()))
        );
    });

    // Following an in-document link navigates within the active tab (still 2 tabs).
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item(ws.into(), doc_c.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_c.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_c.into()))
        );
    });
}

/// Temporary notes live strictly in device-local storage without creating
/// workspace documents, carry across workspace switches, prompt before closing
/// when non-empty, promote cleanly into workspace documents, and expire by TTL.
#[gpui_kit::test]
fn temporary_notes_stay_local_carry_across_workspaces_expire_and_promote_to_workspace(
    cx: &mut TestAppContext,
) {
    use crate::shared::scratch::{SCRATCH_WORKSPACE, ScratchTtl};
    use gpui_kit::component::WindowExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws_a, doc_a, ws_b) = {
        let mut eng = engine.lock().unwrap();
        let ws_a = eng.create_workspace("Alpha", 2).unwrap();
        let doc_a = eng
            .create_document(ws_a, "Alpha Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        let ws_b = eng.create_workspace("Beta", 4).unwrap();
        (ws_a, doc_a, ws_b)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Open Alpha's document, then open a temporary note beside it.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_a.into(), window, cx);
            wb.open_temporary_note(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let scratch_id = cx.read(|cx| {
        let wb = workbench.read(cx);
        let (ws, id) = wb
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .expect("temporary note tab active");
        assert_eq!(ws, SCRATCH_WORKSPACE);
        assert!(wb.editor().unwrap().read(cx).is_scratch());
        id
    });

    // No new workspace document was created in Alpha.
    assert_eq!(engine.lock().unwrap().documents(ws_a).unwrap().len(), 1);

    // Edit title & body of the temporary note.
    cx.update_window(handle, |_, window, cx| {
        let editor = workbench.read(cx).editor().unwrap().clone();
        editor.update(cx, |ed, cx| {
            ed.title_input()
                .update(cx, |input, cx| input.set_value("Scratch Idea", window, cx));
            ed.body().update(cx, |body, cx| {
                body.set_value("# Idea\n\nTemporary body", window, cx)
            });
            ed.save_now(cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let note = workbench
            .read(cx)
            .scratch_note(scratch_id)
            .expect("scratch note stored locally");
        assert_eq!(note.title, "Scratch Idea");
        assert_eq!(note.body, "# Idea\n\nTemporary body");
    });

    // Switch to Beta: Alpha's document closes, while the temporary note carries over!
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_b.into()));
        let docs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(docs, vec![(SCRATCH_WORKSPACE, scratch_id)]);
        assert_eq!(
            wb.editor().unwrap().read(cx).body().read(cx).value(),
            "# Idea\n\nTemporary body"
        );
    });

    // Requesting close on a non-empty temporary note prompts before discarding.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            let pane = wb.layout().focused;
            let active = wb.layout().focused_pane().active;
            wb.request_close_tab(pane, active, window, cx);
        });
        assert!(window.has_active_dialog(cx));
        window.close_all_dialogs(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Promote the temporary note to Beta via Ctrl/Cmd+S (`save_active_or_scratch`).
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.save_active_or_scratch(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let promoted_id = cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.scratch_note(scratch_id).is_none());
        let (ws, res) = wb
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .expect("promoted tab active");
        assert_eq!(ws, ws_b.into());
        assert!(!wb.editor().unwrap().read(cx).is_scratch());
        res
    });
    {
        let eng = engine.lock().unwrap();
        let beta_docs = eng.documents(ws_b).unwrap();
        assert_eq!(beta_docs.len(), 1);
        assert_eq!(beta_docs[0].title, "Scratch Idea");
        assert_eq!(
            eng.document_text(ws_b, promoted_id.into()).unwrap(),
            "# Idea\n\nTemporary body"
        );
    }

    // Empty temporary note closes without prompting; timed temporary note expires cleanly.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_temporary_note(window, cx);
            let pane = wb.layout().focused;
            let active = wb.layout().focused_pane().active;
            wb.request_close_tab(pane, active, window, cx);
        });
        assert!(!window.has_active_dialog(cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_temporary_note(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let expiring_id = cx.read(|cx| {
        workbench
            .read(cx)
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .unwrap()
            .1
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_scratch_ttl(expiring_id, ScratchTtl::OneHour, cx);
            let future = wb.scratch_note(expiring_id).unwrap().updated_at_ms + 2 * 60 * 60 * 1_000;
            wb.prune_expired_scratch_at(future, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.scratch_note(expiring_id).is_none());
        assert!(
            wb.layout()
                .tabs()
                .iter()
                .all(|(_, _, t)| t.document() != Some((SCRATCH_WORKSPACE, expiring_id)))
        );
    });
}
