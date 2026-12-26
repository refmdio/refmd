use super::*;

/// Tables in Rendered editing open individual cells inline (without expanding
/// to raw pipe Markdown), support Tab/Shift+Tab/Enter/Up/Down navigation with
/// auto-row append, and sync edits back to GFM Markdown.
#[gpui_kit::test]
fn rendered_table_inline_cell_editing_and_navigation(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "| A | B |\n| --- | --- |\n| 1 | 2 |".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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

    // Click cell (1, 0) ("1") and edit it inline; the table must not shift vertically.
    let (cell_before_y, cell_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let cell = ElementId::NamedInteger("rendered-table-cell".into(), 1 << 8);
            let before_y = window.find(cell.clone()).bounds().origin.y;
            window.click(cell.clone(), cx);
            window.render_frame(cx);
            let after_y = window.find(cell).bounds().origin.y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        (f32::from(cell_after_y) - f32::from(cell_before_y)).abs() <= 1.0,
        "focusing table shifted cell vertically: before={cell_before_y:?}, after={cell_after_y:?}"
    );
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((1, 0)));
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "1");
    });

    // Type into cell (1, 0) -> updates GFM table in place.
    cx.update_window(handle, |_, window, cx| {
        window.input("0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| --- | --- |\n| 10 | 2 |"
        );
    });

    // Tab moves to (1, 1); Tab again at the last cell appends a new row at (2, 0).
    press(cx, handle, "tab");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((1, 1))));
    press(cx, handle, "tab");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((2, 0)));
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| --- | --- |\n| 10 | 2 |\n|  |  |"
        );
    });

    // Type in new row, Shift+Tab back, Up to header, and align column right.
    cx.update_window(handle, |_, window, cx| {
        window.input("3", cx);
        window.render_frame(cx);
    })
    .unwrap();
    press(cx, handle, "up");
    press(cx, handle, "up");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 0))));
    // Right at the end of header cell (0, 0) moves to (0, 1) at offset 0;
    // Left at offset 0 moves back to (0, 0).
    press(cx, handle, "right");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 1)));
        assert_eq!(rendered.read(cx).input().read(cx).cursor(), 0);
    });
    press(cx, handle, "left");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_table_cell(), Some((0, 0))));
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.table_set_align(
                0,
                0,
                crate::shared::rendered_markdown::TableAlign::Right,
                window,
                cx,
            )
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| A | B |\n| ---: | --- |\n| 10 | 2 |\n| 3 |  |"
        );
    });

    // Open column 0 Grab menu and move column 0 to the right (swaps A and B).
    cx.update_window(handle, |_, window, cx| {
        window.click(ElementId::NamedInteger("table-col-grab".into(), 0), cx);
        window.render_frame(cx);
        window.click(
            ElementId::NamedInteger("table-menu-move-col-right".into(), 0),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| B | A |\n| --- | ---: |\n| 2 | 10 |\n|  | 3 |"
        );
    });

    // Open body row 1 Grab menu and move row 1 down (swaps rows 1 and 2).
    cx.update_window(handle, |_, window, cx| {
        window.click(ElementId::NamedInteger("table-row-grab".into(), 1), cx);
        window.render_frame(cx);
        window.click(
            ElementId::NamedInteger("table-menu-move-row-down".into(), 0),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "| B | A |\n| --- | ---: |\n|  | 3 |\n| 2 | 10 |"
        );
    });
}

/// Callouts (including fold toggle), `$$ ... $$` math blocks, and footnote
/// definitions render cleanly in Rendered editing.
#[gpui_kit::test]
fn rendered_callouts_math_blocks_and_footnotes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "> [!tip]- Hint\n> Hidden body\n\n$$\nE = mc^2\n$$\n\n[^1]: Note text".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let callout = ElementId::NamedInteger("rendered-callout".into(), 0);
        let collapsed_h = window.find(callout.clone()).bounds().size.height;
        window.click(ElementId::NamedInteger("callout-fold".into(), 0), cx);
        window.render_frame(cx);
        let expanded_h = window.find(callout).bounds().size.height;
        assert!(
            expanded_h > collapsed_h,
            "expanding callout should grow height: collapsed={collapsed_h:?}, expanded={expanded_h:?}"
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-math-block".into(), 2))
                .is_some()
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-footnote-def".into(), 4))
                .is_some()
        );
    })
    .unwrap();
}

/// Note embeds (`![[Beta]]`) and external images with width (`![alt|240](url)`)
/// render cleanly in Rendered editing.
#[gpui_kit::test]
fn rendered_embeds_and_external_images(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend
        .texts
        .borrow_mut()
        .insert((WORKSPACE, BETA), "# Beta\n\nEmbedded paragraph".into());
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "![[Beta]]\n\n![sample|240](https://example.com/pic.png)".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-embed".into(), 0))
                .is_some()
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-image".into(), 2))
                .is_some()
        );
    })
    .unwrap();
}

/// Headings and parent list items fold and unfold their child sections in
/// Rendered editing and View mode.
#[gpui_kit::test]
fn rendered_folds_headings_and_nested_lists(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "# Section 1\nBody under 1\n# Section 2\n- parent\n  - child".into(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Unit 1 ("Body under 1") is visible before folding Section 1 (unit 0).
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
                .is_some()
        );
        window.click(
            ElementId::NamedInteger("rendered-fold-toggle".into(), 0),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
                .is_none(),
            "folding heading must hide child paragraph"
        );
        // Unit 2 ("# Section 2") remains visible.
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 2))
                .is_some()
        );
        // Fold parent list item (unit 3) -> hides nested child (unit 4).
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .is_some()
        );
        window.click(
            ElementId::NamedInteger("rendered-fold-toggle".into(), 3),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .is_none(),
            "folding parent list item must hide nested child"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn inline_tag_pills_render_and_click_into_tag_search(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "- タグ：#Tutorial #markdown/guide\n\n#aiueo".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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

    let list_id = ElementId::NamedInteger("rendered-inline".into(), 0);
    let tutorial_offset = "タグ：".len() as u64;
    let tutorial_pill = ElementId::NamedInteger(format!("{list_id}-tag-0").into(), tutorial_offset);

    let para_id = ElementId::NamedInteger("rendered-inline".into(), 2);
    let aiueo_pill = ElementId::NamedInteger(format!("{para_id}-tag-0").into(), 0);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(tutorial_pill.clone()).visible());
        assert!(window.find(aiueo_pill.clone()).visible());
        window.click(tutorial_pill, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.shell.left, crate::shared::shell::LeftView::Search);
        assert_eq!(wb.search.read(cx).value().as_ref(), "#Tutorial");
        assert!(
            rendered.read(cx).active_range().is_none(),
            "clicking inline tag pill must not enter edit mode"
        );
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(aiueo_pill, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.search.read(cx).value().as_ref(), "#aiueo");
    });
}

#[gpui_kit::test]
fn in_document_find_and_replace_steps_replaces_and_undoes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "Alpha first\n\nbeta ALPHA second\n\nalpha third".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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

    // Open Find via command and search case-insensitively.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.run_command(crate::shared::commands::Command::FindInDocument, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.set_find_query("alpha", window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert!(rendered.read(cx).is_find_open());
        assert_eq!(rendered.read(cx).find_status(), Some((1, 3)));
    });

    // Toggle case sensitivity -> only lowercase "alpha" matches.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.toggle_find_case(cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).find_status(), Some((1, 1)));
    });

    // Turn case sensitivity back off: stays anchored at `"alpha third"` (3/3);
    // stepping twice wraps to 1/3 then lands on `"ALPHA second"` (2/3).
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.toggle_find_case(cx);
            assert_eq!(r.find_status(), Some((3, 3)));
            r.find_step(true, window, cx);
            assert_eq!(r.find_status(), Some((1, 3)));
            r.find_step(true, window, cx);
            r.toggle_find_replace(window, cx);
            r.set_find_replacement("Omega", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).find_status(), Some((2, 3)));
    });

    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.replace_current_match(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta Omega second\n\nalpha third"
        );
        assert_eq!(rendered.read(cx).find_status(), Some((2, 2)));
    });

    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert_eq!(r.replace_all_matches(window, cx), 2);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Omega first\n\nbeta Omega second\n\nOmega third"
        );
        assert_eq!(rendered.read(cx).find_status(), Some((0, 0)));
    });

    // One undo reverts Replace All cleanly, second undo reverts Replace One.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta Omega second\n\nalpha third"
        );
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
            r.close_find(window, cx);
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Alpha first\n\nbeta ALPHA second\n\nalpha third"
        );
        assert!(!rendered.read(cx).is_find_open());
    });
}

#[gpui_kit::test]
fn undo_covers_cross_line_selection_replace_and_multiline_footnotes(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "Body[^1]\n\n[^1]: First line\n  Second line".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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

    // Multi-line footnote definition stays grouped and returns both lines for preview.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-footnote-back".into(), 2))
                .is_some()
        );
    })
    .unwrap();

    // Select all across lines, replace, then undo back to the original document.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.select_all(window, cx);
            assert!(r.replace_doc_selection("Cleared", false, window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "Cleared");
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            assert!(r.undo(window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).text(),
            "Body[^1]\n\n[^1]: First line\n  Second line"
        );
    });
}

#[test]
fn inline_tag_and_plugin_completion_triggers_respect_boundaries() {
    use crate::shared::doclinks::{typed_plugin_trigger, typed_tag_open};

    // Heading `#` at line start or `##` must NOT open the tag picker.
    assert!(!typed_tag_open("#", 1..1));
    assert!(!typed_tag_open("line\n#", 6..6));
    assert!(!typed_tag_open("##", 2..2));
    assert!(!typed_tag_open("https://example.com/#", 21..21));

    // Inline `#` after whitespace or Japanese punctuation MUST open it.
    assert!(typed_tag_open("See #", 5..5));
    let jp = "タグ：#";
    assert!(typed_tag_open(jp, jp.len()..jp.len()));

    // Plugin custom prefix trigger fires on exact prefix, not repeated chars.
    assert!(typed_plugin_trigger("note :", 6..6, ":"));
    assert!(!typed_plugin_trigger("note ::", 7..7, ":"));
    assert!(!typed_plugin_trigger("word", 4..4, "word"));
}

#[gpui_kit::test]
fn code_block_copy_button_copies_body_without_entering_edit_mode(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "Intro\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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
    let block_start = "Intro\n\n".len() as u64;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let fence_open_bounds = window
            .find(ElementId::NamedInteger("rendered-block".into(), 2))
            .bounds();
        assert!(
            fence_open_bounds.size.height <= gpui_kit::px(12.),
            "inactive code fence cap must stay compact without button inflation, got {:?}",
            fence_open_bounds.size.height
        );
        window.click(
            ElementId::NamedInteger("code-block-copy".into(), block_start),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("fn main() {\n    println!(\"hi\");\n}")
        );
        assert!(
            rendered.read(cx).active_range().is_none(),
            "clicking copy button should not switch code fence into edit mode"
        );
    });
}

#[gpui_kit::test]
fn shift_click_drag_and_preview_selection_work_accurately(cx: &mut TestAppContext) {
    use gpui_kit::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point, px,
    };

    init(cx);
    let (backend, _) = memory_backend();
    backend.texts.borrow_mut().insert(
        (WORKSPACE, ALPHA),
        "First line here\nSecond line here\n```rust\nlet x = 1;\n```".to_owned(),
    );
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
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

    // Place caret at byte 6 ("First |line here") on unit 0.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| {
            r.edit_unit(0, false, window, cx);
            r.input().update(cx, |input, cx| {
                input.set_selected_range(6..6, cx);
            });
        });
    });

    // Shift+Click on unit 1 ("Second line here") extends selection from byte 6
    // into line 2 without highlighting from column 0 of line 1.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let u1 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 1))
            .bounds();
        let target = point(u1.origin.x + px(40.), u1.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let first_sel = cx.read(|cx| rendered.read(cx).doc_selection_range());
    let first_sel = first_sel.expect("Shift+Click should create a doc_selection");
    assert_eq!(
        first_sel.start, 6,
        "anchor must stay at exact caret offset 6"
    );
    assert!(
        first_sel.end > "First line here\n".len(),
        "selection head must land inside line 2 (got {first_sel:?})"
    );

    // Shift+Click again onto the code line (unit 3) keeps the same anchor 6.
    cx.update_window(handle, |_, window, cx| {
        let u3 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 3))
            .bounds();
        let target = point(u3.origin.x + px(60.), u3.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: target,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let sel = rendered
            .read(cx)
            .doc_selection_range()
            .expect("Shift+Click on code block should extend selection");
        assert_eq!(sel.start, 6);
        assert!(sel.end > "First line here\nSecond line here\n```rust\n".len());
    });

    // Dragging from an active Textarea vertically into the next line promotes
    // seamlessly into doc_selection.
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let active_bounds = window.find("rendered-source").bounds();
        let u1 = window
            .find(ElementId::NamedInteger("rendered-block".into(), 1))
            .bounds();
        let start = point(active_bounds.origin.x + px(24.), active_bounds.center().y);
        let end = point(u1.origin.x + px(48.), u1.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: start,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(MouseMoveEvent {
                position: end,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: end,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let sel = rendered
            .read(cx)
            .doc_selection_range()
            .expect("dragging out of active line should promote to doc_selection");
        assert!(sel.start < "First line here".len());
        assert!(sel.end > "First line here\n".len());
    });

    // Paste replaces an active doc_selection cleanly.
    cx.update(|cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("REPLACED".to_owned()));
    });
    press(cx, handle, "secondary-v");
    cx.read(|cx| {
        assert!(rendered.read(cx).text().contains("REPLACED"));
        assert!(!rendered.read(cx).has_doc_selection());
    });

    // Preview (read-only) mode supports Select All, Copy, and Escape.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(crate::shared::layout::Mode::Preview, window, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::Focusable as _;
        let focus = rendered.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
    })
    .unwrap();
    press(cx, handle, "secondary-a");
    cx.read(|cx| {
        assert!(rendered.read(cx).has_doc_selection());
    });
    press(cx, handle, "secondary-c");
    cx.read(|cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some(rendered.read(cx).text())
        );
    });
    press(cx, handle, "escape");
    cx.read(|cx| {
        assert!(!rendered.read(cx).has_doc_selection());
    });
}
