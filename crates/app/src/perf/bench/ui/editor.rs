use std::rc::Rc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

use crate::perf::bench::{emit_metric, is_full_mode, large_markdown_doc, time};
use crate::shared::layout::{Mode, OpenMode};
use crate::shared::model::ItemId;

#[gpui_kit::test]
#[ignore = "perf measurement"]
fn ui_editor_modes_typing_and_scroll(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let doc_bytes = if is_full_mode() {
        150 * 1024
    } else {
        80 * 1024
    };
    let text = large_markdown_doc(doc_bytes);
    let line_count = text.lines().count();

    // Use on-disk SQLCipher WAL (matching production desktop storage).
    let dir = tempfile::tempdir().unwrap();
    let (backend, engine) =
        crate::desktop::tests::local_backend_on_disk(&dir.path().join("editor.db"));
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("PerfUI", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let doc = eng
            .create_document(workspace, "Large Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(workspace, doc, &text, 3).unwrap();
        doc
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1200.), px(800.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_open_mode(OpenMode::Rendered, cx);
            wb.open_document(ItemId::from(doc), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Warm up 3 frames (font shaping + syntect + layout caches).
    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    }

    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .expect("rendered editor")
    });

    // 1. Live Preview steady-state render_frame (local editor notify, not root workbench)
    let mut frame_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let took = cx
            .update_window(handle, |_, window, cx| {
                rendered.update(cx, |_, cx| cx.notify());
                time(|| window.render_frame(cx)).1
            })
            .unwrap();
        frame_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.rendered_editor_frame",
        "Headless GPUI render_frame (RenderedEditor large doc)",
        frame_samples,
        Some(16.67),
        serde_json::json!({"bytes": text.len(), "lines": line_count}),
    );

    // 2. Real active-block typing (`RenderedEditor::input_changed` -> CRDT -> on-disk save -> 1 render_frame)
    //    NOTE: Do NOT time `window.input(...)` directly, because `gpui_kit::test::window.input`
    //    internally calls `render_frame` twice before/after typing (inflating frame time 3x).
    //    Drain SAVE_DELAY (80ms) before EVERY sample so every sample hits the exact
    //    same leading-edge synchronous save + single render_frame path!
    let editor = cx.read(|cx| workbench.read(cx).active_tab().unwrap().editor.clone());
    let target_unit = cx.read(|cx| {
        rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| {
                matches!(
                    u.kind,
                    crate::shared::rendered_markdown::LiveUnitKind::Paragraph
                )
            })
            .unwrap_or(2)
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(target_unit, true, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Warm up 3 typing cycles
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_millis(120));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let input = rendered.read(cx).input().clone();
            input.update(cx, |state, cx| {
                let mut v = state.value().to_string();
                v.push('w');
                state.set_value(v, window, cx);
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    let mut typing_save_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(120));
        cx.run_until_parked();
        let prev_len = cx.read(|cx| rendered.read(cx).text().len());
        let took = cx
            .update_window(handle, |_, window, cx| {
                time(|| {
                    let input = rendered.read(cx).input().clone();
                    input.update(cx, |state, cx| {
                        let mut v = state.value().to_string();
                        v.push('a');
                        state.set_value(v, window, cx);
                    });
                    rendered.update(cx, |r, cx| r.input_changed(window, cx));
                    window.render_frame(cx);
                })
                .1
            })
            .unwrap();
        cx.run_until_parked();
        let after_len = cx.read(|cx| rendered.read(cx).text().len());
        let synced_len = cx.read(|cx| editor.read(cx).synced_text_len());
        assert_eq!(
            after_len,
            prev_len + 1,
            "typing must update RenderedEditor text"
        );
        assert_eq!(
            synced_len,
            prev_len + 1,
            "typing must persist through on-disk save"
        );
        typing_save_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.rendered_editor_typing_frame",
        "Active-block keystroke + on-disk save + single render_frame",
        typing_save_samples,
        Some(16.67),
        serde_json::json!({"bytes": text.len(), "lines": line_count}),
    );

    // 3. Scrolling frames across the large document (single render_frame per step;
    //    do NOT wrap `window.scroll(...)`, which calls `render_frame` 3 extra times!)
    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| {
            let moved = rendered.update(cx, |r, cx| r.scroll_by_pixels(240.0, cx));
            assert!(moved, "scroll must move viewport");
            window.render_frame(cx);
        })
        .unwrap();
    }
    let mut scroll_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let prev_y = cx.read(|cx| rendered.read(cx).scroll_offset_y());
        let took = cx
            .update_window(handle, |_, window, cx| {
                time(|| {
                    let moved = rendered.update(cx, |r, cx| r.scroll_by_pixels(240.0, cx));
                    assert!(moved, "scroll must move viewport");
                    window.render_frame(cx);
                })
                .1
            })
            .unwrap();
        let next_y = cx.read(|cx| rendered.read(cx).scroll_offset_y());
        assert!((next_y - prev_y).abs() > 0.5, "scroll offset must change");
        scroll_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.rendered_editor_scroll_frame",
        "240px scroll step + single render_frame (RenderedEditor large doc)",
        scroll_samples,
        Some(16.67),
        serde_json::json!({"bytes": text.len(), "lines": line_count}),
    );

    // 4. Source mode frame (notify active editor, matching RenderedEditor scope)
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| wb.set_mode(Mode::Source, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
        })
        .unwrap();
    }
    let mut source_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let took = cx
            .update_window(handle, |_, window, cx| {
                editor.update(cx, |_, cx| cx.notify());
                time(|| window.render_frame(cx)).1
            })
            .unwrap();
        source_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.source_editor_frame",
        "Headless GPUI render_frame (Source mode large doc)",
        source_samples,
        Some(16.67),
        serde_json::json!({"bytes": text.len(), "lines": line_count}),
    );

    // 5. Read-only Preview mode frame
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| wb.set_mode(Mode::Preview, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| {
            rendered.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
        })
        .unwrap();
    }
    let mut preview_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let took = cx
            .update_window(handle, |_, window, cx| {
                rendered.update(cx, |_, cx| cx.notify());
                time(|| window.render_frame(cx)).1
            })
            .unwrap();
        preview_samples.push(took);
    }
    emit_metric(
        "ui",
        "ui.preview_mode_frame",
        "Headless GPUI render_frame (Read-only Preview mode large doc)",
        preview_samples,
        Some(16.67),
        serde_json::json!({"bytes": text.len(), "lines": line_count}),
    );
}
