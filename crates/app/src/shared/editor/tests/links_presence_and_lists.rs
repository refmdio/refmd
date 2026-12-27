use super::*;

#[gpui_kit::test]
fn others_carets_show_and_this_device_s_are_sent(cx: &mut TestAppContext) {
    init(cx);
    let (backend, senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(BETA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(0, false, window, cx));
    });
    assert_eq!(*backend.opened_presence.borrow(), [BETA]);

    // This device's caret is sent when it moves.
    press(cx, handle, "end");
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(backend.sent_presence.borrow().last(), Some(&(BETA, 9, 9)));

    // Another person's selection is drawn with their name and color.
    senders
        .presence
        .unbounded_send(PresenceUpdate {
            workspace: WORKSPACE,
            resource: BETA,
            device: "d1".into(),
            person: crate::shared::model::Person::Member {
                account: ItemId([7; 16]),
                email: Some("ana@example.com".into()),
            },
            anchor: 0,
            head: 4,
            view_presence: None,
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let trigger = ElementId::NamedInteger("present".into(), 1);
        assert!(window.find(trigger.clone()).visible());
        window.click(trigger, cx);
        window.render_frame(cx);
        assert!(window.find("present-list").visible());
    })
    .unwrap();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let carets = wb.carets((WORKSPACE, BETA));
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].name, "ana@example.com");
        // The selection is tinted; the caret is a bar with a user badge at its end.
        let editor = wb.editor().unwrap().read(cx);
        assert_eq!(editor.presence_ranges(cx), vec![0..4_usize]);
        let carets = editor.carets();
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].at, 4);
        assert_eq!(carets[0].name.as_ref(), "ana@example.com");
        let rendered = wb.active_tab().unwrap().rendered.as_ref().unwrap().read(cx);
        let at = rendered.input().read(cx).range_to_bounds(&(4..4)).unwrap();
        assert_eq!(at.size.width, gpui_kit::px(0.));
        assert!(at.size.height > gpui_kit::px(0.));
    });

    // After a few seconds, the inline caret badge hides while the caret and
    // collaborator list entry stay active.
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let carets = wb.carets((WORKSPACE, BETA));
        assert_eq!(carets.len(), 1);
        assert_eq!(carets[0].name, "ana@example.com");
        assert!(!carets[0].show_label);
        let editor = wb.editor().unwrap().read(cx);
        assert_eq!(editor.carets().len(), 1);
        assert!(editor.carets()[0].name.is_empty());
    });

    // Rendered editing draws it too; a caret not repeated disappears.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(45));
    cx.run_until_parked();
    cx.read(|cx| assert!(workbench.read(cx).carets((WORKSPACE, BETA)).is_empty()));
}

#[gpui_kit::test]
fn links_to_documents_go_in_at_the_caret(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    let link = format!(
        "[Beta]({})",
        crate::shared::links::document_link(WORKSPACE, BETA)
    );

    // Typing `[[` in Source mode opens the document link picker; Escape closes
    // it and typing `[[` again lets you narrow and insert the link.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        let last = rendered.read(cx).units().len() - 1;
        rendered.update(cx, |rendered, cx| {
            rendered.edit_unit(last, true, window, cx);
        });
    });
    cx.update_window(handle, |_, window, cx| window.input(" see [[", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.input("Bet", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text_by_resource(ALPHA),
        format!("# Alpha\n\nFirst paragraph\n\n- one\n- two see {link}")
    );

    // The command does the same in the block being edited in rendered
    // editing.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(Command::LinkToDocument, window, cx)
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text_by_resource(ALPHA),
        format!("# Alpha\n\nFirst paragraph{link}\n\n- one\n- two see {link}")
    );
}

/// Enter continues and ends Markdown lists, Tab and Shift+Tab indent and
/// outdent items, each as one undoable edit; Escape still leaves the text,
/// and nothing happens while an input method composes.
#[gpui_kit::test]
fn the_source_continues_lists_and_indents_items(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;

    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    let body = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .active_tab()
                .unwrap()
                .editor
                .read(cx)
                .body()
                .clone()
        })
    };
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Source, window, cx);
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        let last = rendered.read(cx).units().len() - 1;
        rendered.update(cx, |rendered, cx| {
            rendered.edit_unit(last, true, window, cx);
        });
    });
    let text = |cx: &mut TestAppContext| body(cx).read_with(cx, |body, _| body.value().to_string());
    let start = text(cx);
    assert!(start.ends_with("- two"), "{start:?}");

    press(cx, handle, "enter");
    assert_eq!(text(cx), format!("{start}\n- "));
    // One undo takes the whole continuation back.
    press(cx, handle, "secondary-z");
    assert_eq!(text(cx), start);

    press(cx, handle, "enter");
    cx.update_window(handle, |_, window, cx| window.input("three", cx))
        .unwrap();
    press(cx, handle, "tab");
    assert_eq!(text(cx), format!("{start}\n  - three"));
    press(cx, handle, "shift-tab");
    assert_eq!(text(cx), format!("{start}\n- three"));
    // Enter in the empty item that follows ends the list.
    press(cx, handle, "enter enter");
    assert_eq!(text(cx), format!("{start}\n- three\n"));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text_by_resource(ALPHA),
        format!("{start}\n- three\n")
    );

    // While text is composed, Enter is the input method's.
    act(cx, handle, &workbench, |wb, window, cx| {
        let input = wb
            .active_tab()
            .unwrap()
            .rendered
            .as_ref()
            .unwrap()
            .read(cx)
            .input()
            .clone();
        input.update(cx, |input, cx| {
            let end = input.value().len();
            input.set_selected_range(end..end, cx);
            input.replace_text_in_range(None, "- ", window, cx);
            input.replace_and_mark_text_in_range(None, "に", None, window, cx);
            assert!(input.is_composing());
        });
    });
    press(cx, handle, "enter");
    assert!(!text(cx).contains("に\n- "), "{:?}", text(cx));

    // Escape leaves the text for the controls before it (WCAG 2.1.2).
    press(cx, handle, "escape escape");
    let input = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .as_ref()
            .unwrap()
            .read(cx)
            .input()
            .clone()
    });
    let focused = cx
        .update_window(handle, |_, window, cx| {
            gpui_kit::Focusable::focus_handle(&input, cx).is_focused(window)
        })
        .unwrap();
    assert!(!focused);
}

/// In rendered editing, the list block being edited as Markdown takes
/// Enter, Tab, and Shift+Tab as the source does.
#[gpui_kit::test]
fn rendered_editing_continues_lists(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Rendered, window, cx);
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        // The last list item, with the caret at its end.
        rendered.update(cx, |rendered, cx| rendered.edit_unit(5, true, window, cx));
    });
    let block = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let rendered = workbench
                .read(cx)
                .active_tab()
                .unwrap()
                .rendered
                .clone()
                .unwrap();
            rendered.read(cx).input().read(cx).value().to_string()
        })
    };
    assert_eq!(block(cx), "- two");
    // Pressing Enter creates a new list item line; previous items render and
    // only the new `- ` line stays active.
    press(cx, handle, "enter");
    assert_eq!(block(cx), "- ");
    press(cx, handle, "tab");
    assert_eq!(block(cx), "  - ");
    press(cx, handle, "shift-tab");
    assert_eq!(block(cx), "- ");
    press(cx, handle, "enter");
    assert_eq!(block(cx), "");
    // One undo takes the end of the list back.
    press(cx, handle, "secondary-z");
    assert_eq!(block(cx), "- ");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text_by_resource(ALPHA),
        "# Alpha\n\nFirst paragraph\n\n- one\n- two\n- "
    );
}

/// Enter in the title goes on to the text without putting a line break in
/// it: the keystroke ends at the title.
#[gpui_kit::test]
fn enter_in_the_title_goes_to_the_text_unchanged(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _senders) = memory_backend();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx)
    });
    act(cx, handle, &workbench, |wb, window, cx| {
        let editor = wb.active_tab().unwrap().editor.clone();
        let title = editor.read(cx).title_input().clone();
        title.update(cx, |title, cx| title.focus(window, cx));
    });
    let text = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let editor = workbench.read(cx).active_tab().unwrap().editor.clone();
            editor.read(cx).body().read(cx).value().to_string()
        })
    };
    let before = text(cx);
    let title_focused = cx
        .update_window(handle, |_, window, cx| {
            let editor = workbench.read(cx).active_tab().unwrap().editor.clone();
            let title = editor.read(cx).title_input().clone();
            gpui_kit::Focusable::focus_handle(&title, cx).is_focused(window)
        })
        .unwrap();
    assert!(title_focused);
    // As a browser delivers it: an Enter the page leaves unhandled goes on
    // as the browser's line break, which the web client dispatches as Enter
    // again in a later event, to whatever has focus by then.
    let enter = gpui_kit::Keystroke::parse("enter").unwrap();
    let unhandled = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .dispatch_event(
                    gpui_kit::PlatformInput::KeyDown(gpui_kit::KeyDownEvent {
                        keystroke: enter.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                )
                .propagate
        })
        .unwrap();
    cx.run_until_parked();
    if unhandled {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_keystroke(enter, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(handle, |_, window, cx| window.input("x", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(text(cx), format!("x{before}"));
}

#[test]
fn only_a_typed_pair_of_brackets_opens_the_picker() {
    use crate::shared::doclinks::typed_wiki_open;
    assert!(typed_wiki_open("see [[", 6..6));
    assert!(!typed_wiki_open("see [[[", 7..7));
    assert!(!typed_wiki_open("see [[x", 7..7));
    assert!(!typed_wiki_open("see [[", 4..6), "a selection");
}

/// Resting the pointer on a link to a document in the view shows the
/// document in a card under it, which stays while the pointer moves onto
/// it, and closes on Escape, or once the pointer has left the link and the
/// card (F-ORG-3, WCAG 1.4.13).
#[gpui_kit::test]
fn resting_on_a_document_link_previews_the_document(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{point, px};
    init(cx);
    let (backend, _senders) = memory_backend();
    let link = crate::shared::links::document_link(WORKSPACE, BETA);
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        format!("[Beta link]({link}) and more words after it"),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    let rest = |cx: &mut TestAppContext, at| {
        cx.update_window(handle, |_, window, cx| window.pointer_move(at, None, cx))
            .unwrap();
        cx.run_until_parked();
    };
    let shown = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .link_preview
                .as_ref()
                .is_some_and(|preview| preview.shown && preview.target == (WORKSPACE, BETA))
        })
    };
    let wait = |cx: &mut TestAppContext, millis| {
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };

    // Where the link is: the pointer sweeps the preview content until it rests on it.
    let area = cx
        .update_window(handle, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            window.find("preview-content").bounds()
        })
        .unwrap();
    let pending = |cx: &mut TestAppContext| cx.read(|cx| workbench.read(cx).link_preview.is_some());
    let mut on_link = None;
    'sweep: for dy in (0..400).step_by(6) {
        for dx in (0..240).step_by(12) {
            let at = point(area.left() + px(dx as f32), area.top() + px(dy as f32));
            rest(cx, at);
            if pending(cx) {
                on_link = Some(at);
                break 'sweep;
            }
        }
    }
    let on_link = on_link.expect("a point on the link");
    rest(cx, on_link + point(px(1.), px(0.)));
    assert!(!shown(cx), "not before the pointer has rested");
    wait(cx, 500);
    assert!(shown(cx), "the preview shows after a rest on the link");
    let card = cx
        .update_window(handle, |_, window, _| {
            use gpui_kit::test::TestWindowExt as _;
            window.find("link-preview").bounds()
        })
        .unwrap();
    assert!(card.top() > on_link.y, "the card is under the link");
    let loaded = cx.read(|cx| {
        workbench
            .read(cx)
            .link_preview
            .as_ref()
            .is_some_and(|preview| preview.loaded())
    });
    assert!(loaded, "the card shows the linked document");

    // The pointer moves onto the card, and the card stays.
    rest(cx, card.center());
    wait(cx, 500);
    assert!(shown(cx), "the card stays while the pointer is on it");

    // Escape closes it.
    cx.update_window(handle, |_, window, cx| window.key_down("escape", false, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(!shown(cx), "Escape closes the card");

    // Shown again, it closes once the pointer has left the link and the card.
    rest(cx, on_link);
    rest(cx, on_link + point(px(1.), px(0.)));
    wait(cx, 500);
    assert!(shown(cx));
    rest(cx, point(px(5.), px(5.)));
    wait(cx, 100);
    assert!(
        shown(cx),
        "not at once: the pointer may be on its way to the card"
    );
    wait(cx, 400);
    assert!(!shown(cx), "closed once the pointer stayed away");
}

/// Front matter shows as the document's properties in the view and in
/// rendered editing, where clicking it edits it as Markdown (F-EDIT-8).
#[gpui_kit::test]
fn front_matter_shows_as_properties(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    init(cx);
    let (backend, _senders) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "---\ntags: [work, idea]\ndraft: true\n---\n# Alpha\n\nBody".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.open_document(ALPHA, window, cx);
        wb.set_mode(Mode::Preview, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("properties").is_some(),
            "the view shows properties"
        );
    })
    .unwrap();

    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Rendered, window, cx);
    });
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
        let rendered = rendered.read(cx);
        assert_eq!(
            rendered.units()[0].kind,
            crate::shared::rendered_markdown::LiveUnitKind::FrontMatter
        );
        assert_eq!(
            rendered.units()[1].kind,
            crate::shared::rendered_markdown::LiveUnitKind::Heading(1)
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("properties").is_some(),
            "rendered editing shows properties"
        );
    })
    .unwrap();
    // In Live Preview, valid frontmatter stays an interactive Properties widget
    // (never expanding into raw `---` YAML).
    act(cx, handle, &workbench, |wb, window, cx| {
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        rendered.update(cx, |rendered, cx| rendered.edit_unit(0, true, window, cx));
    });
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_range(), None);
    });

    // Toggling the `draft` checkbox edits ONLY that entry surgically in YAML.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(ElementId::NamedInteger("prop-checkbox".into(), 1), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let text = rendered.read(cx).text();
        assert!(
            text.contains("tags: [work, idea]\ndraft: false\n---"),
            "unexpected frontmatter after checkbox toggle: {text:?}"
        );
    });

    // Adding a property via "+ Add property" inserts cleanly before `---`.
    cx.update_window(handle, |_, window, cx| {
        window.click("properties-add-button", cx);
        window.render_frame(cx);
        window.input("author", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let text = rendered.read(cx).text();
        assert!(
            text.contains("draft: false\nauthor:\n---"),
            "unexpected frontmatter after add property: {text:?}"
        );
    });

    // Switching to Source mode shows raw YAML frontmatter lines + scaled headings.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Source, window, cx);
    });
    cx.read(|cx| {
        let r = rendered.read(cx);
        assert_eq!(
            r.display_mode(),
            crate::shared::rendered::DisplayMode::Source
        );
        assert_eq!(
            r.units()[0].kind,
            crate::shared::rendered_markdown::LiveUnitKind::FrontMatterLine { is_delimiter: true }
        );
        assert_eq!(
            r.units()[1].kind,
            crate::shared::rendered_markdown::LiveUnitKind::FrontMatterLine {
                is_delimiter: false
            }
        );
        assert!(
            r.units()
                .iter()
                .any(|u| u.kind == crate::shared::rendered_markdown::LiveUnitKind::Heading(1))
        );
    });
}

#[gpui_kit::test]
fn cursor_navigation_moves_smoothly_between_body_properties_and_title(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "---\ntags: [work]\ndraft: true\nauthor: Alice\n---\n\n# Body Heading".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });
    let (rendered, title_input) = cx.read(|cx| {
        let tab = workbench.read(cx).active_tab().unwrap();
        (
            tab.rendered.clone().unwrap(),
            tab.editor.read(cx).title_input().clone(),
        )
    });

    // Start editing the first body unit (`# Body Heading`) at column 0.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| {
            let body_idx = r
                .units()
                .iter()
                .position(|u| u.kind == crate::shared::rendered_markdown::LiveUnitKind::Heading(1))
                .unwrap();
            r.edit_unit(body_idx, false, window, cx);
        });
    });

    // Up from `# Body Heading` moves to the blank line above it, then Up again
    // enters the last property row (`author`), climbing through `draft` -> `tags`
    // -> inline Title.
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_range(), None);
        assert_eq!(rendered.read(cx).props_input_value(cx), "author");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "draft");
    });
    // Tab moves from `draft` key to `draft` checkbox; Space toggles it in YAML!
    press(cx, handle, "tab");
    press(cx, handle, "space");
    cx.read(|cx| {
        assert!(
            rendered.read(cx).text().contains("draft: false"),
            "Space on focused checkbox property must toggle it: {:?}",
            rendered.read(cx).text()
        );
    });
    // Shift+Tab returns to `draft` key; Up -> `tags` -> Up -> inline Title!
    press(cx, handle, "shift-tab");
    press(cx, handle, "up");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "tags");
    });
    press(cx, handle, "up");
    cx.update_window(handle, |_, window, cx| {
        assert!(
            title_input.focus_handle(cx).is_focused(window),
            "pressing Up from top property row must focus inline Title"
        );
    })
    .unwrap();

    // Down from inline Title enters first property (`tags`), then Down ->
    // `draft` -> `author` -> first body unit (blank line) -> `# Body Heading`.
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "tags");
    });
    press(cx, handle, "down");
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "author");
    });
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Body Heading"
        );
    });

    // Left at offset 0 of `# Body Heading` -> blank line -> Left again enters
    // last property value (`Alice`).
    press(cx, handle, "left");
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).props_input_value(cx), "Alice");
    });

    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(Mode::Source, window, cx);
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    });
    press(cx, handle, "up");
    cx.update_window(handle, |_, window, cx| {
        assert!(
            title_input.focus_handle(cx).is_focused(window),
            "pressing Up on line 0 in Source mode must focus inline Title"
        );
    })
    .unwrap();
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "---");
    });
}
