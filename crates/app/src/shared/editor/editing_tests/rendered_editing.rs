use super::*;

#[gpui_kit::test]
fn rendered_editing_edits_blocks_as_markdown(cx: &mut TestAppContext) {
    init(cx);
    let (backend, senders) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    // A document opens in rendered editing, as the settings say.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
    });
    let rendered = cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        wb.active_tab().unwrap().rendered.clone().unwrap()
    });
    cx.read(|cx| {
        let rendered = rendered.read(cx);
        assert_eq!(rendered.units().len(), 6);
        assert_eq!(rendered.active_range(), None);
    });

    // Clicking a rendered block shows its Markdown with the caret at its end.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input(" more", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        "# Alpha\n\nFirst paragraph more\n\n- one\n- two"
    );

    // The arrow keys move line by line (including blank lines).
    press(cx, handle, "up");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "");
    });
    press(cx, handle, "up");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "# Alpha");
    });

    // A change from others waits while an input method composes, and is
    // kept when the composition ends.
    cx.update_window(handle, |_, window, cx| {
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "か", None, window, cx)
        });
    })
    .unwrap();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "# Alpha\n\nFirst paragraph more\n\n- one\n- two\n- three".into(),
    );
    senders
        .events
        .unbounded_send(BackendEvent::Changed {
            workspaces: vec![WORKSPACE],
            documents: vec![(WORKSPACE, ALPHA)],
            account: false,
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx);
        assert!(input.is_composing());
        assert_eq!(input.value().as_ref(), "# Alphaか");
    });
    cx.update_window(handle, |_, window, cx| {
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "か", window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        backend.text(ALPHA),
        "# Alphaか\n\nFirst paragraph more\n\n- one\n- two\n- three"
    );
    cx.read(|cx| assert_eq!(rendered.read(cx).units().len(), 7));

    // Escape shows every block rendered again; the preview and the source
    // show the same text.
    press(cx, handle, "escape");
    cx.read(|cx| assert_eq!(rendered.read(cx).active_range(), None));
    press(cx, handle, "enter");
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx).value();
        assert_eq!(input.as_ref(), "# Alphaか");
    });
    press(cx, handle, "escape");
    // Ctrl+E reads the document, and edits it again.
    press(cx, handle, "ctrl-e");
    cx.read(|cx| assert_eq!(workbench.read(cx).mode(), Some(Mode::Preview)));
    press(cx, handle, "ctrl-e");
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.mode(), Some(Mode::Rendered));
        let body = wb.editor().unwrap().read(cx).body().read(cx).value();
        assert!(body.starts_with("# Alphaか"));
    });
}

/// Line-native Live Preview: blank lines split into a new active line,
/// Backspace/Delete merge adjacent lines, Left/Right cross line boundaries,
/// formatting shortcuts wrap selections, and clicking below appends a line.
#[gpui_kit::test]
fn rendered_live_preview_splits_merges_navigates_and_formats(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        window.focus(&wb.focus, cx);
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

    // 1. Typing `\n\n` at the end of a paragraph renders it and opens a fresh
    // empty active block below.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input("\n\n", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let r = rendered.read(cx);
        assert_eq!(r.input().read(cx).value().as_ref(), "");
        assert!(r.active_range().is_some());
    });

    // 2. Typing into the new block and pressing Backspace twice at offset 0
    // first removes the blank line, then merges back into the previous line.
    cx.update_window(handle, |_, window, cx| {
        window.input("Second", cx);
        window.render_frame(cx);
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..0, cx));
        });
    })
    .unwrap();
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "Second"
        );
    });
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraphSecond"
        );
    });

    // 3. Left at offset 0 crosses to the blank line then `# Alpha`, and Right
    // crosses back line by line.
    cx.update_window(handle, |_, _window, cx| {
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..0, cx));
        });
    })
    .unwrap();
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
    });
    press(cx, handle, "left");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Alpha"
        );
    });
    press(cx, handle, "right");
    press(cx, handle, "right");
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraphSecond"
        );
    });

    // 4. Inline formatting toggle (`**` bold) wraps and unwraps the selection.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(0..5, cx));
            assert!(r.toggle_format("**", window, cx));
        });
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "**First** paragraphSecond"
        );
    });

    // 5. Clicking the empty canvas tail appends a new paragraph at the end.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.append_block(window, cx));
        window.input("Tail note", cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert!(rendered.read(cx).text().ends_with("\n\nTail note"));
    });
}

/// Neovim mode inside Rendered (Live Preview) editing: Normal motions move
/// the active block across the document without typing into the Textarea,
/// Insert mode focuses the active block's input, and `<Esc>` returns to Normal.
#[gpui_kit::test]
fn rendered_editing_works_with_neovim_modes_and_motions(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use std::cell::RefCell;

    struct MockNvim {
        sent: RefCell<Vec<String>>,
        events: RefCell<Vec<crate::shared::nvim::NvimEvent>>,
        wakers: RefCell<Vec<futures::channel::mpsc::UnboundedSender<()>>>,
    }
    impl MockNvim {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                sent: RefCell::new(Vec::new()),
                events: RefCell::new(vec![crate::shared::nvim::NvimEvent::Ready]),
                wakers: RefCell::new(Vec::new()),
            })
        }
        fn push(&self, ev: crate::shared::nvim::NvimEvent) {
            self.events.borrow_mut().push(ev);
            for w in self.wakers.borrow().iter() {
                let _ = w.unbounded_send(());
            }
        }
    }
    impl crate::shared::nvim::NvimRuntime for MockNvim {
        fn is_ready(&self) -> bool {
            true
        }
        fn send_input(&self, keys: &str) {
            self.sent.borrow_mut().push(keys.to_owned());
        }
        fn sync_text(&self, _text: &str, _cursor: Option<(usize, usize)>) {}
        fn set_cursor(&self, _line: usize, _col: usize) {}
        fn set_clipboard(&self, _text: &str, _keys: Option<&str>) {}
        fn drain_events(&self) -> Vec<crate::shared::nvim::NvimEvent> {
            self.events.borrow_mut().drain(..).collect()
        }
        fn subscribe_wake(&self) -> futures::channel::mpsc::UnboundedReceiver<()> {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            if !self.events.borrow().is_empty() {
                let _ = tx.unbounded_send(());
            }
            self.wakers.borrow_mut().push(tx);
            rx
        }
    }

    init(cx);
    let (backend, _) = Memory::new();
    let (handle, workbench) = open(cx, &backend);
    let mock = MockNvim::new();
    let mock_rt: Rc<dyn crate::shared::nvim::NvimRuntime> = mock.clone();
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
        wb.open_document(ALPHA, window, cx);
        wb.nvim.enabled = true;
        let editor = wb.active_tab().unwrap().editor.clone();
        editor.update(cx, |ed, cx| ed.set_nvim(Some(mock_rt), window, cx));
        let rendered = wb.active_tab().unwrap().rendered.clone().unwrap();
        window.focus(&rendered.focus_handle(cx), cx);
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

    // Moving Neovim's cursor to line 2 (`First paragraph`) activates block 1
    // in Normal mode with focus staying on the rendered editor (not input).
    mock.push(crate::shared::nvim::NvimEvent::StateChanged(
        crate::shared::nvim::NvimState {
            mode: crate::shared::nvim::NvimMode::Normal,
            line: 2,
            col: 0,
            ..Default::default()
        },
    ));
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraph"
        );
    });

    // Pressing `j` in Normal mode forwards to Neovim without typing into input.
    press(cx, handle, "j");
    assert!(
        mock.sent.borrow().iter().any(|k| k == "j"),
        "Normal mode key should be forwarded to Neovim: {:?}",
        mock.sent.borrow()
    );
    cx.read(|cx| {
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First paragraph"
        );
    });

    // Entering Insert mode focuses the active block's input; `<Esc>` flushes
    // and sends `<Esc>` to Neovim.
    mock.push(crate::shared::nvim::NvimEvent::StateChanged(
        crate::shared::nvim::NvimState {
            mode: crate::shared::nvim::NvimMode::Insert,
            line: 2,
            col: 15,
            ..Default::default()
        },
    ));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert!(
            rendered
                .read(cx)
                .input()
                .focus_handle(cx)
                .is_focused(window)
        );
    })
    .unwrap();
    press(cx, handle, "escape");
    assert!(
        mock.sent.borrow().iter().any(|k| k.contains("<Esc>")),
        "Escape in Insert mode should be forwarded to Neovim: {:?}",
        mock.sent.borrow()
    );
}

/// Clicking a rendered line must not shift the layout of following lines
/// (0px vertical jump) and must place the caret near the clicked column rather
/// than jumping to the end of the line.
#[gpui_kit::test]
fn rendered_click_has_zero_vertical_jump_and_accurate_caret(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{MouseButton, point, px};
    init(cx);
    let (backend, _) = Memory::new();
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
    let (u3_before, u3_after) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let u2 = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 2))
                .unwrap()
                .bounds();
            let u3_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .unwrap()
                .bounds();
            // Click near the 5th character of unit 2 ("First paragraph").
            let click_pt = point(u2.origin.x + px(40.), u2.center().y);
            window.pointer_down(click_pt, MouseButton::Left, cx);
            window.pointer_up(click_pt, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let u3_after = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .unwrap()
                .bounds();
            (u3_before, u3_after)
        })
        .unwrap();
    cx.run_until_parked();
    let cursor = cx.read(|cx| rendered.read(cx).input().read(cx).cursor());
    let y_delta = (f32::from(u3_after.origin.y) - f32::from(u3_before.origin.y)).abs();
    assert!(
        y_delta <= 1.0,
        "clicking paragraph shifted following line by {y_delta}px (before={:?}, after={:?})",
        u3_before.origin.y,
        u3_after.origin.y
    );
    assert!(
        cursor > 0 && cursor < "First paragraph".len(),
        "clicking middle of line should place caret inside text, got cursor={cursor}"
    );

    // Clicking a Heading must also cause 0px vertical jump.
    cx.update_window(handle, |_, window, cx| {
        let u0 = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
            .unwrap()
            .bounds();
        let u1_before = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
            .unwrap()
            .bounds();
        window.pointer_down(u0.center(), MouseButton::Left, cx);
        window.pointer_up(u0.center(), MouseButton::Left, cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let u1_after = window
            .try_find(ElementId::NamedInteger("rendered-block".into(), 1))
            .unwrap()
            .bounds();
        let h_delta = (f32::from(u1_after.origin.y) - f32::from(u1_before.origin.y)).abs();
        assert!(
            h_delta <= 1.0,
            "clicking heading shifted following line by {h_delta}px (before={:?}, after={:?})",
            u1_before.origin.y,
            u1_after.origin.y
        );
    })
    .unwrap();
}

/// Normal (non-Neovim) mode in Rendered editing supports Shift+Up/Down/Left/Right
/// cross-line selection, Ctrl+A select-all, Copy, and Backspace deletion.
#[gpui_kit::test]
fn rendered_shift_arrows_and_select_all_select_across_lines(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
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

    // Start at the end of "First paragraph" (unit 2) and press Shift+Up twice
    // to select across the blank line into "# Alpha".
    act(cx, handle, &workbench, |wb, window, cx| {
        let r = wb.active_tab().unwrap().rendered.clone().unwrap();
        r.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
    });
    press(cx, handle, "shift-up");
    press(cx, handle, "shift-up");
    cx.read(|cx| {
        let sel = rendered.read(cx).doc_selection_range().unwrap();
        assert_eq!(sel, 7.."# Alpha\n\nFirst paragraph".len());
    });

    // Backspace deletes the entire cross-line selection and updates the doc.
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert!(!rendered.read(cx).has_doc_selection());
        assert_eq!(rendered.read(cx).text(), "# Alpha\n\n- one\n- two");
    });

    // Ctrl/Cmd+A selects the entire document, and Backspace clears it.
    press(cx, handle, "secondary-a");
    cx.read(|cx| {
        let sel = rendered.read(cx).doc_selection_range().unwrap();
        assert_eq!(sel, 0.."# Alpha\n\n- one\n- two".len());
    });
    press(cx, handle, "backspace");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "");
    });
}

/// Pressing Enter after a closing code fence (or Down on the closing fence at
/// the end of the document) exits the code block onto a new line below.
#[gpui_kit::test]
fn rendered_can_exit_fenced_code_block_with_enter_or_down(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = Memory::new();
    backend
        .texts
        .borrow_mut()
        .insert(ALPHA, "```rust\nfn main() {}\n```".into());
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

    // 1. Enter after closing fence (unit 2) releases the code block onto a new line.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        window.render_frame(cx);
        window.input("\n", cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
        assert_eq!(rendered.read(cx).units().len(), 4);
    });

    // 2. Backspace merges back onto the closing fence, then pressing Down at
    // document end creates a new line below and exits the code block.
    press(cx, handle, "backspace");
    press(cx, handle, "down");
    cx.read(|cx| {
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
        assert_eq!(rendered.read(cx).units().len(), 4);
    });
}

/// A fenced code block stays compact when inactive, reveals both opening and
/// closing fences when the cursor enters any line inside it, places the caret
/// accurately on click, and keeps zero layout shift while navigating within it.
#[gpui_kit::test]
fn rendered_code_block_click_has_zero_text_shift(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;
    use gpui_kit::{MouseButton, point, px};
    init(cx);
    let (backend, _) = Memory::new();
    backend.texts.borrow_mut().insert(
        ALPHA,
        "```rust\nfn main() {}\nlet x = 1;\n```\nAfter code".into(),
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
    let (open_before, close_before, code1_before, code1_after, fences_revealed) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Inactive: fences are hidden as compact caps.
            assert!(
                window
                    .try_find(ElementId::NamedInteger(
                        "rendered-code-fence-open".into(),
                        0
                    ))
                    .is_none()
            );
            assert!(
                window
                    .try_find(ElementId::NamedInteger(
                        "rendered-code-fence-close".into(),
                        3
                    ))
                    .is_none()
            );
            let open_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
                .expect("opening fence cap should be rendered")
                .bounds();
            let code1_before = window
                .try_find(ElementId::NamedInteger("rendered-code-line".into(), 1))
                .expect("first code line should be rendered")
                .bounds();
            let close_before = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 3))
                .expect("closing fence cap should be rendered")
                .bounds();

            // Click inside line 1: both fences appear and caret lands near click X.
            let click_pt = point(code1_before.origin.x + px(24.), code1_before.center().y);
            window.pointer_down(click_pt, MouseButton::Left, cx);
            window.pointer_up(click_pt, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let open_revealed = window
                .try_find(ElementId::NamedInteger(
                    "rendered-code-fence-open".into(),
                    0,
                ))
                .is_some();
            let close_revealed = window
                .try_find(ElementId::NamedInteger(
                    "rendered-code-fence-close".into(),
                    3,
                ))
                .is_some();
            let line1_len = "fn main() {}".len();
            let code1_after = rendered
                .read(cx)
                .input()
                .read(cx)
                .range_to_bounds(&(0..line1_len))
                .expect("active code line bounds should be laid out");
            (
                open_before,
                close_before,
                code1_before,
                code1_after,
                open_revealed && close_revealed,
            )
        })
        .unwrap();
    cx.run_until_parked();
    let caret_after_click = cx.read(|cx| rendered.read(cx).input().read(cx).cursor());

    // Measure line 2 and the following paragraph while inside the code block,
    // then click line 2 and verify zero X/Y shift.
    let (code2_before_nav, code2_after_nav, after_before_nav, after_after_nav) = cx
        .update_window(handle, |_, window, cx| {
            let code2_before_nav = window
                .try_find(ElementId::NamedInteger("rendered-code-line".into(), 2))
                .expect("second code line should be rendered")
                .bounds();
            let after_before_nav = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .expect("paragraph after code block should be rendered")
                .bounds();
            let click2 = point(
                code2_before_nav.origin.x + px(24.),
                code2_before_nav.center().y,
            );
            window.pointer_down(click2, MouseButton::Left, cx);
            window.pointer_up(click2, MouseButton::Left, cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let line2_len = "let x = 1;".len();
            let code2_after_nav = rendered
                .read(cx)
                .input()
                .read(cx)
                .range_to_bounds(&(0..line2_len))
                .expect("second active code line bounds should be laid out");
            let after_after_nav = window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 4))
                .expect("paragraph after code block should still be rendered")
                .bounds();
            (
                code2_before_nav,
                code2_after_nav,
                after_before_nav,
                after_after_nav,
            )
        })
        .unwrap();
    let total_two_line_height = f32::from(close_before.bottom()) - f32::from(open_before.top());
    assert!(
        total_two_line_height <= 80.0,
        "two-line code block should stay compact when inactive, got {total_two_line_height}px"
    );
    assert!(
        fences_revealed,
        "entering a code block must reveal both opening and closing fences"
    );
    assert!(
        caret_after_click > 0 && caret_after_click < "fn main() {}".len(),
        "click inside code line should place caret near click X, got {caret_after_click}"
    );
    let dx1 = (f32::from(code1_after.origin.x) - f32::from(code1_before.origin.x)).abs();
    assert!(
        dx1 <= 1.0,
        "code text X shifted by {dx1}px on enter: before={:?}, after={:?}",
        code1_before.origin,
        code1_after.origin
    );
    let dx2 = (f32::from(code2_after_nav.origin.x) - f32::from(code2_before_nav.origin.x)).abs();
    let dy2 = (f32::from(code2_after_nav.origin.y) - f32::from(code2_before_nav.origin.y)).abs();
    let following_dy =
        (f32::from(after_after_nav.origin.y) - f32::from(after_before_nav.origin.y)).abs();
    assert!(
        dx2 <= 1.0 && dy2 <= 1.0 && following_dy <= 1.0,
        "navigating within code block shifted layout (dx={dx2}px, dy={dy2}px, following_dy={following_dy}px)"
    );
}

/// Long documents in Rendered editing and View mode must scroll vertically on
/// wheel events.
#[gpui_kit::test]
fn rendered_editor_scrolls_long_documents(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point, px};
    init(cx);
    let (backend, _) = Memory::new();
    let long_doc = (0..80)
        .map(|i| format!("Paragraph line number {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    backend.texts.borrow_mut().insert(ALPHA, long_doc);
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
    let (before_y, after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            window.scroll(
                "rendered-editor",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        after_y < before_y,
        "rendered editor did not scroll on wheel event: before={before_y:?}, after={after_y:?}"
    );

    // Switch to View (Preview) mode and verify scrolling still works.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(crate::shared::layout::Mode::Preview, window, cx);
    });
    let (view_before_y, view_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            window.scroll(
                "rendered-editor",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        view_after_y < view_before_y,
        "view mode did not scroll on wheel event: before={view_before_y:?}, after={view_after_y:?}"
    );

    // Moving the caret to an off-screen line near the bottom scrolls the
    // viewport automatically to keep the caret visible.
    act(cx, handle, &workbench, |wb, window, cx| {
        wb.set_mode(crate::shared::layout::Mode::Rendered, window, cx);
    });
    let (caret_before_y, caret_after_y) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before_y = rendered.read(cx).scroll_offset().y;
            let last_unit = rendered.read(cx).units().len().saturating_sub(1);
            rendered.update(cx, |r, cx| r.edit_unit(last_unit, true, window, cx));
            window.render_frame(cx);
            window.render_frame(cx);
            let after_y = rendered.read(cx).scroll_offset().y;
            (before_y, after_y)
        })
        .unwrap();
    assert!(
        caret_after_y < caret_before_y - px(200.),
        "moving caret to bottom line did not scroll viewport: before={caret_before_y:?}, after={caret_after_y:?}"
    );
}
