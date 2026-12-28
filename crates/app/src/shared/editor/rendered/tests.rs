use std::collections::HashMap;

use super::{line_number_at, rebase, relative_line_number_label, resolve_hover_document_url};
use crate::shared::model::ItemId;

#[test]
fn local_edits_apply_on_top_of_others() {
    assert_eq!(
        rebase("# A\n\nbody", "# A\n\nbody text", "# A!\n\nbody"),
        "# A!\n\nbody text"
    );
    assert_eq!(rebase("same", "same", "other"), "other");
}

#[test]
fn hybrid_relative_line_numbers() {
    assert_eq!(line_number_at("a\nb\nc", 0), 1);
    assert_eq!(line_number_at("a\nb\nc", 2), 2);
    assert_eq!(line_number_at("a\nb\nc", 4), 3);
    assert_eq!(relative_line_number_label(5, 5), "5");
    assert_eq!(relative_line_number_label(2, 5), "3");
    assert_eq!(relative_line_number_label(9, 5), "4");
}

#[test]
fn resolves_wikilink_titles_for_hover_preview() {
    let ws = ItemId([1; 16]);
    let doc = ItemId([2; 16]);
    let mut docs = HashMap::new();
    docs.insert("markdown 記法ガイド".to_owned(), doc);
    let expected = crate::shared::links::document_link(ws, doc);
    assert_eq!(
        resolve_hover_document_url("Markdown 記法ガイド", ws, &docs),
        Some(expected.clone())
    );
    assert_eq!(
        resolve_hover_document_url("Markdown 記法ガイド#テーブル", ws, &docs),
        Some(expected.clone())
    );
    assert_eq!(
        resolve_hover_document_url(&expected, ws, &docs),
        Some(expected)
    );
    assert_eq!(
        resolve_hover_document_url("https://example.com", ws, &docs),
        None
    );
    assert_eq!(resolve_hover_document_url("#テーブル", ws, &docs), None);
}

#[test]
fn selection_byte_mapping_overlays_word_bounds_and_auto_scroll() {
    use super::{compute_drag_scroll_delta, overlay_background_highlights, word_range_at};
    use crate::shared::rendered_markdown::{
        map_display_byte_to_source_byte, map_source_byte_to_display_byte,
    };
    use gpui_kit::{Bounds, HighlightStyle, Hsla, point, px, size};

    let raw = "Hello **world**!";
    let display = "Hello world!";
    assert_eq!(map_source_byte_to_display_byte(raw, display, 0), 0);
    assert_eq!(map_source_byte_to_display_byte(raw, display, 8), 6);
    assert_eq!(map_source_byte_to_display_byte(raw, display, 13), 11);
    assert_eq!(map_display_byte_to_source_byte(raw, display, 0), 0);
    assert_eq!(map_display_byte_to_source_byte(raw, display, 6), 6);
    assert_eq!(map_display_byte_to_source_byte(raw, display, 11), 13);
    assert_eq!(
        map_display_byte_to_source_byte(raw, display, display.len()),
        raw.len()
    );

    let bg = Hsla {
        h: 0.5,
        s: 0.5,
        l: 0.5,
        a: 0.25,
    };
    let fg = Hsla {
        h: 0.1,
        s: 0.5,
        l: 0.5,
        a: 1.0,
    };
    let base = vec![(
        0..10,
        HighlightStyle {
            color: Some(fg),
            ..Default::default()
        },
    )];
    let merged = overlay_background_highlights(12, base, &[(4..8, bg)]);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0].0, 0..4);
    assert_eq!(merged[0].1.background_color, None);
    assert_eq!(merged[1].0, 4..8);
    assert_eq!(merged[1].1.color, Some(fg));
    assert_eq!(merged[1].1.background_color, Some(bg));
    assert_eq!(merged[2].0, 8..10);
    assert_eq!(merged[2].1.background_color, None);

    assert_eq!(word_range_at("alpha beta_1 gamma", 8), 6..12);
    assert_eq!(word_range_at("alpha\nbeta", 7), 6..10);

    let viewport = Bounds::new(point(px(0.), px(100.)), size(px(400.), px(300.)));
    assert!(compute_drag_scroll_delta(px(250.), viewport).is_none());
    let up = compute_drag_scroll_delta(px(90.), viewport).unwrap();
    assert!(up < px(0.));
    let down = compute_drag_scroll_delta(px(420.), viewport).unwrap();
    assert!(down > px(0.));
}

#[test]
fn precomputed_unit_start_lines_match_line_number_at_across_all_blocks() {
    use super::helpers::unit_start_lines;
    use crate::shared::rendered_markdown::{split_live_units, split_source_units};

    let doc = "\
---
title: Perf Doc
tags:
  - alpha
---

# Heading 1

First paragraph with **bold** and `code`.

```rust
fn main() {
    println!(\"hello\");
}
```

> [!note]+ Collapsible
> Inside callout
> Second callout line

| Col A | Col B |
| ----- | ----- |
| 1     | 2     |

$$
E = mc^2
$$

Final line
";
    for units in [split_live_units(doc), split_source_units(doc)] {
        let lines = unit_start_lines(doc, &units);
        assert_eq!(lines.len(), units.len());
        for (idx, unit) in units.iter().enumerate() {
            assert_eq!(
                lines[idx],
                line_number_at(doc, unit.range.start),
                "mismatch at unit {idx} ({:?})",
                unit.kind
            );
        }
    }
}

#[test]
fn fast_single_line_unit_guard_rejects_all_structural_edits() {
    use super::helpers::can_fast_patch_single_line_unit;
    use crate::shared::rendered_markdown::LiveUnitKind;

    assert!(can_fast_patch_single_line_unit(
        &LiveUnitKind::Paragraph,
        "Plain prose line",
        "Plain prose linex",
        false,
    ));
    assert!(can_fast_patch_single_line_unit(
        &LiveUnitKind::CodeLine {
            block_start: 10,
            is_last_unclosed: false,
        },
        "    let x = 1;",
        "    let x = 12;",
        false,
    ));

    // Reject newlines, blanking, footnote indent, pipe table chars, and block markers.
    for bad in [
        "Plain\nline",
        "",
        "   ",
        "  indented continuation",
        "\ttabbed",
        "a | b",
        "# heading",
        "- bullet",
        "* bullet",
        "+ bullet",
        "> quote",
        "```rust",
        "~~~",
        "$$math$$",
        "![[Embed]]",
        "[^1]: foot",
        "1. ordered",
        ":---",
    ] {
        assert!(
            !can_fast_patch_single_line_unit(
                &LiveUnitKind::Paragraph,
                "Plain prose line",
                bad,
                false
            ),
            "expected Paragraph fast-path rejection for {bad:?}"
        );
    }

    // Reject fence closing inside a CodeLine.
    assert!(!can_fast_patch_single_line_unit(
        &LiveUnitKind::CodeLine {
            block_start: 10,
            is_last_unclosed: false,
        },
        "let x = 1;",
        "```",
        false,
    ));
}

#[test]
fn rope_matches_verifies_large_multibyte_ropes_without_allocating() {
    use crate::shared::editor::rope_matches;
    use gpui_kit::component::input::Rope;

    let mut large = String::new();
    for i in 0..1500 {
        large.push_str(&format!("Line {i}: 日本語と🦀 emoji prose segment.\n"));
    }
    let rope = Rope::from(large.as_str());
    assert!(rope_matches(&rope, &large));

    let mut mutated = large.clone();
    mutated.push('!');
    assert!(!rope_matches(&rope, &mutated));

    let mut same_len_diff = large.clone();
    let last_ascii = same_len_diff.len() - 1;
    same_len_diff.replace_range(last_ascii..last_ascii + 1, "?");
    assert!(!rope_matches(&rope, &same_len_diff));
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn virtualized_large_doc_culls_offscreen_rows_caches_highlights_and_scrolls(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::{Mode, OpenMode};
    use crate::shared::rendered_markdown::LiveUnitKind;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, ElementId, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let mut sections = Vec::new();
    for s in 0..30 {
        sections.push(format!(
            "## Section {s}\n\nParagraph {s} alpha beta gamma delta.\n\n```rust\nfn block_{s}() -> usize {{\n    {s} + 1\n}}\n```"
        ));
    }
    sections.push("## Tail Section\n\nUniqueNeedleAtBottom paragraph.".to_owned());
    let doc_text = sections.join("\n\n");

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine.lock().unwrap().create_workspace("Perf", 2).unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Virtualized", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, &doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1000.), px(640.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let (rendered, editor) = cx.read(|cx| {
        let tab = workbench.read(cx).active_tab().unwrap();
        (tab.rendered.clone().unwrap(), tab.editor.clone())
    });

    let last_unit_idx = cx.read(|cx| rendered.read(cx).units().len() - 1);

    // 1. At top of document, unit 0 is mounted while the far bottom unit is virtualized (culled).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
                .is_some(),
            "top unit must be mounted"
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger(
                    "rendered-block".into(),
                    last_unit_idx as u64
                ))
                .is_none(),
            "far off-screen bottom unit must be culled by List virtualization"
        );
    })
    .unwrap();

    // 2. Fast-path keystroke in top paragraph updates RenderedEditor + DocumentEditor + FIFO save
    //    without invalidating per-block syntect highlight cache entries.
    let para_idx = cx.read(|cx| {
        rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| matches!(u.kind, LiveUnitKind::Paragraph))
            .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(para_idx, true, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    let cached_blocks_before = cx.read(|cx| rendered.read(cx).per_block_highlights.entries.len());
    assert!(
        (1..30).contains(&cached_blocks_before),
        "expected lazy per-block syntect cache to highlight only visible code blocks (got {cached_blocks_before})"
    );

    let prev_len = cx.read(|cx| rendered.read(cx).text().len());
    for step in 0..8 {
        if step > 0 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(120));
            cx.run_until_parked();
        }
        let step_prev = cx.read(|cx| rendered.read(cx).text().len());
        cx.update_window(handle, |_, window, cx| {
            let input = rendered.read(cx).input().clone();
            input.update(cx, |state, cx| {
                let mut v = state.value().to_string();
                v.push('Z');
                state.set_value(v, window, cx);
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(rendered.read(cx).text().len(), step_prev + 1);
            assert_eq!(
                editor.read(cx).synced_text_len(),
                step_prev + 1,
                "every 120ms-spaced keystroke must persist immediately on the leading edge (step {step})"
            );
        });
    }

    cx.read(|cx| {
        let r = rendered.read(cx);
        let ed = editor.read(cx);
        assert_eq!(r.text().len(), prev_len + 8);
        assert_eq!(ed.synced_text_len(), prev_len + 8);
        assert!(ed.body_matches(r.text(), cx));
        assert_eq!(
            r.per_block_highlights.entries.len(),
            cached_blocks_before,
            "typing in prose paragraph must reuse existing per-block syntect cache entries"
        );
        // Verify downstream CodeFenceOpen block_start shifted by +8 and code_block_body works.
        let first_fence_start = r
            .units()
            .iter()
            .find_map(|u| match u.kind {
                LiveUnitKind::CodeFenceOpen { block_start, .. } => Some(block_start),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            r.code_block_body(first_fence_start),
            "fn block_0() -> usize {\n    0 + 1\n}"
        );
    });

    // 3. scroll_by_pixels moves scroll_offset_y cleanly on each step and lazily
    //    highlights newly revealed code blocks.
    for _ in 0..5 {
        let prev_y = cx.read(|cx| rendered.read(cx).scroll_offset_y());
        let moved = cx
            .update_window(handle, |_, window, cx| {
                let m = rendered.update(cx, |r, cx| r.scroll_by_pixels(240.0, cx));
                window.render_frame(cx);
                m
            })
            .unwrap();
        let next_y = cx.read(|cx| rendered.read(cx).scroll_offset_y());
        assert!(moved && (next_y - prev_y).abs() > 1.0);
    }
    let cached_blocks_after_scroll =
        cx.read(|cx| rendered.read(cx).per_block_highlights.entries.len());
    assert!(
        cached_blocks_after_scroll > cached_blocks_before,
        "scrolling down must lazily highlight newly visible code blocks ({cached_blocks_after_scroll} <= {cached_blocks_before})"
    );

    // 4. Find jumps to an off-screen match at the bottom of the virtualized list and mounts it.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.open_find(false, window, cx);
            r.set_find_query("UniqueNeedleAtBottom", window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(ElementId::NamedInteger(
                    "rendered-block".into(),
                    last_unit_idx as u64
                ))
                .is_some(),
            "revealing find match at bottom must scroll virtualized list and mount target block"
        );
    })
    .unwrap();

    // 5. Mode sweep (Source -> Preview -> Rendered) keeps ListState item count synchronized.
    for mode in [Mode::Source, Mode::Preview, Mode::Rendered] {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| wb.set_mode(mode, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let r = rendered.read(cx);
            assert_eq!(r.list_state.item_count(), r.display_rows.len());
        });
    }
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn live_remote_edit_during_inflight_async_set_text_merges_and_rebases_cleanly(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("Collab", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Shared", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, "Remote: 0\n\nLocal: x", 3)
            .unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(600.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let (rendered, editor) = cx.read(|cx| {
        let tab = workbench.read(cx).active_tab().unwrap();
        (tab.rendered.clone().unwrap(), tab.editor.clone())
    });

    // Case 1: Local edits line 3 ("Local: xa"), starting an in-flight async `set_text`.
    // Before `set_text` settles on the foreground executor, a remote collaborator edit
    // arrives ("Remote: 1") and triggers `refresh_body`. When `set_text` settles,
    // `remote_waiting` must drain automatically and subsequent local typing must NOT
    // overwrite "Remote: 1".
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        window.render_frame(cx);

        let input = rendered.read(cx).input().clone();
        input.update(cx, |state, cx| {
            state.set_value("Local: xa", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));

        // Simulate remote collaborator CRDT merge landing while `set_text` is still in flight.
        backend
            .engine()
            .set_document_text(ws, doc, "Remote: 1\n\nLocal: xa", 10)
            .unwrap();
        editor.update(cx, |ed, cx| ed.refresh_body(window, cx));
    })
    .unwrap();

    // Settling the in-flight `set_text` must automatically drain `remote_waiting`.
    cx.run_until_parked();

    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "Remote: 1\n\nLocal: xa");
        assert!(editor.read(cx).body_matches("Remote: 1\n\nLocal: xa", cx));
    });

    // Subsequent local keystroke in RenderedEditor preserves "Remote: 1".
    cx.update_window(handle, |_, window, cx| {
        // Advance past SAVE_DELAY cooldown or let trailing/immediate save run.
        let input = rendered.read(cx).input().clone();
        input.update(cx, |state, cx| {
            state.set_value("Local: xab", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        editor.update(cx, |ed, cx| ed.save_now(cx));
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        backend.engine().document_text(ws, doc).unwrap(),
        "Remote: 1\n\nLocal: xab"
    );

    // Case 2: Burst local keystroke typed BEFORE in-flight `set_text` settles while
    // `remote_waiting` is already pending must rebase onto the remote edit instead of
    // overwriting it.
    cx.update_window(handle, |_, window, cx| {
        let input = rendered.read(cx).input().clone();
        input.update(cx, |state, cx| {
            state.set_value("Local: xabc", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        // Force immediate in-flight `set_text("Remote: 1\n\nLocal: xabc")`.
        editor.update(cx, |ed, cx| ed.save_now(cx));

        // Remote edit "Remote: 2" arrives while `set_text` is in flight (`remote_waiting = true`).
        backend
            .engine()
            .set_document_text(ws, doc, "Remote: 2\n\nLocal: xabc", 20)
            .unwrap();
        editor.update(cx, |ed, cx| ed.refresh_body(window, cx));

        // User types ANOTHER keystroke 'd' in the same frame before `set_text` settles!
        input.update(cx, |state, cx| {
            state.set_value("Local: xabcd", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        assert_eq!(rendered.read(cx).text(), "Remote: 2\n\nLocal: xabcd");
        assert!(
            editor
                .read(cx)
                .body_matches("Remote: 2\n\nLocal: xabcd", cx)
        );
    });
    assert_eq!(
        backend.engine().document_text(ws, doc).unwrap(),
        "Remote: 2\n\nLocal: xabcd"
    );
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn same_frame_active_unit_switch_and_edit_preserves_all_display_rows(
    cx: &mut gpui_kit::TestAppContext,
) {
    use super::DisplayRow;
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, ElementId, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("Switch", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Rows", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(
            ws,
            d,
            "Paragraph Alpha\n\nParagraph Beta\n\nParagraph Gamma",
            3,
        )
        .unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(600.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // Frame 1: Activate Paragraph Alpha (unit 0) and render so `active_list_ix == Some(1)`.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(0, true, window, cx));
        window.render_frame(cx);
    })
    .unwrap();

    // Frame 2: Move `self.active` to Paragraph Beta (unit 2) AND type into it in the
    // SAME frame before `window.render_frame` runs `sync_display_items`.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(2, true, window, cx));
        let input = rendered.read(cx).input().clone();
        input.update(cx, |state, cx| {
            state.set_value("Paragraph Beta!", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        window.render_frame(cx);

        // Paragraph Alpha (unit 0) must remain mounted as a rendered unit, and
        // Paragraph Beta (unit 2) must appear once as ActiveInput (not duplicated).
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 0))
                .is_some(),
            "Paragraph Alpha must remain mounted after same-frame switch+edit on Paragraph Beta"
        );
        assert!(
            window
                .try_find(ElementId::NamedInteger("rendered-block".into(), 2))
                .is_none(),
            "Paragraph Beta is the active input and must not also render as an inactive unit"
        );
    })
    .unwrap();

    cx.read(|cx| {
        let r = rendered.read(cx);
        assert_eq!(
            r.text(),
            "Paragraph Alpha\n\nParagraph Beta!\n\nParagraph Gamma"
        );
        let unit_indices: Vec<usize> = r
            .display_rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Unit { unit_index } => Some(*unit_index),
                _ => None,
            })
            .collect();
        assert_eq!(unit_indices, vec![0, 1, 3, 4]);
        let active_rows = r
            .display_rows
            .iter()
            .filter(|row| matches!(row, DisplayRow::ActiveInput { .. }))
            .count();
        assert_eq!(active_rows, 1);
    });
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn offscreen_focused_header_and_active_input_do_not_poison_hit_testing(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, MouseButton, MouseDownEvent, WindowBounds, WindowOptions, point,
        px, size,
    };
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let doc_text = (0..80)
        .map(|i| format!("Paragraph line number {i} with hit-testable text."))
        .collect::<Vec<_>>()
        .join("\n\n");

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine.lock().unwrap().create_workspace("Hits", 2).unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Long Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, &doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(500.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let (rendered, editor) = cx.read(|cx| {
        let tab = workbench.read(cx).active_tab().unwrap();
        (tab.rendered.clone().unwrap(), tab.editor.clone())
    });

    // 1. Focus `title_input` in Header (ix == 0), verify `header_bottom` is recorded at top,
    //    then scroll far down so Header is off-screen while still focused.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |ed, cx| ed.focus_title(window, cx));
        window.render_frame(cx);
        assert!(rendered.read(cx).header_bottom.get().is_some());

        for _ in 0..4 {
            rendered.update(cx, |r, cx| {
                r.scroll_by_pixels(350.0, cx);
            });
            window.render_frame(cx);
        }

        let r = rendered.read(cx);
        assert!(
            r.list_state.logical_scroll_top().item_ix > 5,
            "expected Header scrolled off-screen"
        );
        assert!(
            r.header_bottom.get().is_none(),
            "off-screen focused Header painted at viewport.bottom() must NOT poison header_bottom"
        );

        // Pointer hit-testing on a visible mid-document paragraph must succeed (not be blocked by header_bottom).
        let visible_hit = r
            .unit_hits
            .borrow()
            .iter()
            .find(|h| !h.range.is_empty())
            .map(|h| (h.range.clone(), h.bounds.center()))
            .expect("expected visible non-empty unit hit");
        rendered.update(cx, |r, cx| {
            r.begin_pointer_selection(
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(visible_hit.1.x, visible_hit.1.y),
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                },
                window,
                cx,
            );
        });
        assert!(
            rendered.read(cx).last_click_offset.is_some_and(|off| {
                off >= visible_hit.0.start && off <= visible_hit.0.end
            }),
            "begin_pointer_selection must hit visible mid-document unit when focused Header is off-screen"
        );
    })
    .unwrap();

    // 2. Scroll back to top, focus `ActiveInput` at unit 0, then scroll far down so
    //    `ActiveInput` is off-screen while still focused; verify it does NOT poison `unit_hits`.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.list_state.scroll_to(gpui_kit::ListOffset::default());
            r.edit_unit(0, true, window, cx);
        });
        window.render_frame(cx);
        assert!(
            rendered
                .read(cx)
                .unit_hits
                .borrow()
                .iter()
                .any(|h| h.is_active)
        );

        for _ in 0..4 {
            rendered.update(cx, |r, cx| {
                r.scroll_by_pixels(350.0, cx);
            });
            window.render_frame(cx);
        }

        let r = rendered.read(cx);
        let vp = r.list_state.viewport_bounds();
        let hits = r.unit_hits.borrow();
        assert!(!hits.is_empty());
        assert!(
            !hits.iter().any(|h| h.is_active),
            "off-screen focused ActiveInput must NOT be recorded in unit_hits"
        );
        for hit in hits.iter() {
            assert!(
                hit.bounds.top() < vp.bottom() && hit.bounds.bottom() > vp.top(),
                "every unit_hits entry must intersect the visible viewport"
            );
        }
    })
    .unwrap();
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn typing_above_folded_heading_and_collapsed_callout_preserves_fold_offsets(
    cx: &mut gpui_kit::TestAppContext,
) {
    use super::DisplayRow;
    use crate::shared::layout::OpenMode;
    use crate::shared::rendered_markdown::LiveUnitKind;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let initial = "\
---
title: Fold Test
---

Intro prose above fold.

## Folded Section

Hidden paragraph inside folded section.

### Nested Subheading

## After Fold

> [!note]+ Expandable Callout
> Callout body line";

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine.lock().unwrap().create_workspace("Folds", 2).unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Folds", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, initial, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(600.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    let (intro_idx, heading_start, callout_start) = cx.read(|cx| {
        let r = rendered.read(cx);
        let intro = r
            .units()
            .iter()
            .position(|u| &r.text()[u.range.clone()] == "Intro prose above fold.")
            .unwrap();
        let heading = r
            .units()
            .iter()
            .find(|u| &r.text()[u.range.clone()] == "## Folded Section")
            .unwrap()
            .range
            .start;
        let callout = r
            .units()
            .iter()
            .find(|u| matches!(u.kind, LiveUnitKind::Callout { .. }))
            .unwrap()
            .range
            .start;
        (intro, heading, callout)
    });

    // Fold `## Folded Section` and collapse the callout, then edit the intro paragraph
    // above them via BOTH the single-line fast path and a multi-line structural edit.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.toggle_fold(heading_start, cx);
            r.toggle_callout_fold(callout_start, false, cx);
            r.edit_unit(intro_idx, true, window, cx);
        });
        window.render_frame(cx);

        // 1. Fast-path single-line typing above folded blocks.
        let input = rendered.read(cx).input().clone();
        input.update(cx, |state, cx| {
            state.set_value("Intro prose above fold — longer now!", window, cx);
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        window.render_frame(cx);

        // 2. Structural multi-line edit above folded blocks.
        input.update(cx, |state, cx| {
            state.set_value(
                "Intro prose above fold — longer now!\n\nInserted second paragraph.",
                window,
                cx,
            );
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        window.render_frame(cx);
    })
    .unwrap();

    cx.read(|cx| {
        let r = rendered.read(cx);
        let new_heading_idx = r
            .units()
            .iter()
            .position(|u| &r.text()[u.range.clone()] == "## Folded Section")
            .unwrap();
        let new_heading_start = r.units()[new_heading_idx].range.start;
        assert!(
            r.folded_starts.contains(&new_heading_start),
            "folded_starts must shift to new heading byte offset"
        );

        let hidden_idx = r
            .units()
            .iter()
            .position(|u| &r.text()[u.range.clone()] == "Hidden paragraph inside folded section.")
            .unwrap();
        let hidden_shown = r
            .display_rows
            .iter()
            .any(|row| matches!(row, DisplayRow::Unit { unit_index } if *unit_index == hidden_idx));
        assert!(
            !hidden_shown,
            "folded child paragraph must remain hidden after typing above folded heading"
        );

        let new_callout_start = r
            .units()
            .iter()
            .find(|u| matches!(u.kind, LiveUnitKind::Callout { .. }))
            .unwrap()
            .range
            .start;
        assert_eq!(
            r.callout_collapsed.get(&new_callout_start),
            Some(&true),
            "callout_collapsed must shift to new callout byte offset"
        );
    });
}

#[rstest::rstest]
#[case::empty("", 0, 1)]
#[case::single_line_no_newline("hello", 0, 1)]
#[case::single_line_no_newline_end("hello", 5, 1)]
#[case::single_line_lf("hello\n", 6, 2)]
#[case::single_line_crlf("hello\r\n", 7, 2)]
#[case::multibyte_cjk_emoji("日本語\n🚀テスト", "日本語\n".len(), 2)]
fn line_number_at_tracks_newline_and_multibyte_offsets(
    #[case] doc: &str,
    #[case] byte_offset: usize,
    #[case] expected_line: usize,
) {
    assert_eq!(line_number_at(doc, byte_offset), expected_line);
}

#[rstest::rstest]
#[case::empty_doc("", 0)]
#[case::single_line("alpha", 1)]
#[case::single_line_lf("alpha\n", 1)]
#[case::single_line_crlf("alpha\r\n", 1)]
#[case::cjk_and_emoji("こんにちは 🌍\n\n次の段落 🚀", 2)]
fn live_units_and_start_lines_stay_on_char_boundaries(#[case] doc: &str, #[case] min_units: usize) {
    use super::helpers::unit_start_lines;
    use crate::shared::rendered_markdown::split_live_units;

    let units = split_live_units(doc);
    assert!(units.len() >= min_units, "doc={doc:?} units={units:?}");
    let starts = unit_start_lines(doc, &units);
    assert_eq!(starts.len(), units.len());
    for (unit, start_line) in units.iter().zip(starts.iter()) {
        assert!(doc.is_char_boundary(unit.range.start));
        assert!(doc.is_char_boundary(unit.range.end));
        assert_eq!(*start_line, line_number_at(doc, unit.range.start));
    }
}

#[rstest::rstest]
#[case::cjk_bold("前 **日本語** 後", "前 日本語 後")]
#[case::emoji_italic("Hi *🚀✨*!", "Hi 🚀✨!")]
fn multibyte_source_display_mapping_roundtrips_on_boundaries(
    #[case] raw: &str,
    #[case] display: &str,
) {
    use crate::shared::rendered_markdown::{
        map_display_byte_to_source_byte, map_source_byte_to_display_byte,
    };

    for (idx, _) in raw.char_indices() {
        let mapped = map_source_byte_to_display_byte(raw, display, idx);
        assert!(mapped <= display.len());
        assert!(display.is_char_boundary(mapped));
    }
    for (idx, _) in display.char_indices() {
        let mapped = map_display_byte_to_source_byte(raw, display, idx);
        assert!(mapped <= raw.len());
        assert!(raw.is_char_boundary(mapped));
    }
}

#[rstest::rstest]
#[case::single_line(1, 1, "1", "1", "1")]
#[case::nineteen_lines(19, 10, "9", "10", "9")]
#[case::twenty_lines(20, 20, "19", "20", "20")]
#[case::twenty_one_lines(21, 1, "1", "1", "20")]
fn source_units_assign_contiguous_start_lines_and_relative_gutter_labels(
    #[case] doc_lines: usize,
    #[case] active_line: usize,
    #[case] expected_first_label: &str,
    #[case] expected_active_label: &str,
    #[case] expected_last_label: &str,
) {
    use super::helpers::{relative_line_number_label, unit_char_ranges, unit_start_lines};
    use crate::shared::rendered_markdown::split_source_units;

    let doc = (1..=doc_lines)
        .map(|i| format!("Line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let units = split_source_units(&doc);
    assert_eq!(units.len(), doc_lines);
    let starts = unit_start_lines(&doc, &units);
    assert_eq!(starts, (1..=doc_lines).collect::<Vec<_>>());

    let char_ranges = unit_char_ranges(&doc, &units);
    assert_eq!(char_ranges.len(), doc_lines);
    assert_eq!(
        char_ranges.last().map(|(_, end)| *end),
        Some(doc.chars().count())
    );

    assert_eq!(
        relative_line_number_label(1, active_line),
        expected_first_label
    );
    assert_eq!(
        relative_line_number_label(active_line, active_line),
        expected_active_label
    );
    assert_eq!(
        relative_line_number_label(doc_lines, active_line),
        expected_last_label
    );
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn live_preview_preserves_scroll_position_on_line_breaks_merges_and_tall_block_edits(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let mut blocks = Vec::new();
    for i in 0..80 {
        if i == 42 {
            // A single long paragraph that soft-wraps across ~15+ visual lines
            // (>350px tall) so we can scroll partially into it and edit mid-block.
            let repeated = (0..45)
                .map(|w| format!("tall-wrapped-segment-{w}"))
                .collect::<Vec<_>>()
                .join(" ");
            blocks.push(format!("TALL_PARAGRAPH_ANCHOR {repeated}"));
        } else {
            blocks.push(format!(
                "Paragraph {i}: Live preview scroll stability check with enough prose to measure."
            ));
        }
    }
    let doc_text = blocks.join("\n\n");

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("Scroll", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Long Scroll Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, &doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(520.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    // 1. Scroll halfway down, click a visible paragraph in the middle of the
    //    viewport, insert line breaks (changing `display_rows.len()`), and
    //    merge back with Backspace — scroll position must not jump.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for _ in 0..4 {
            rendered.update(cx, |r, cx| r.scroll_by_pixels(320.0, cx));
            window.render_frame(cx);
        }

        let vp = rendered.read(cx).list_state.viewport_bounds();
        let mid_y = vp.center().y;
        let (target_unit_idx, click_pt) = {
            let r = rendered.read(cx);
            let (start, center) = r
                .unit_hits
                .borrow()
                .iter()
                .filter(|h| !h.range.is_empty())
                .min_by(|a, b| {
                    let da = (f32::from(a.bounds.center().y) - f32::from(mid_y)).abs();
                    let db = (f32::from(b.bounds.center().y) - f32::from(mid_y)).abs();
                    da.total_cmp(&db)
                })
                .map(|h| (h.range.start, h.bounds.center()))
                .expect("expected visible paragraph near viewport center");
            let u_idx = r
                .unit_index_for_byte(start)
                .expect("unit index for visible hit");
            (u_idx, center)
        };

        let top_before_click = rendered.read(cx).list_state.logical_scroll_top();
        let y_before_click = rendered.read(cx).scroll_offset().y;
        assert!(
            top_before_click.item_ix > 5,
            "expected scrolled mid-document, got {top_before_click:?}"
        );

        rendered.update(cx, |r, cx| {
            r.edit_unit_at_point(target_unit_idx, click_pt, window, cx)
        });
        window.render_frame(cx);
        window.render_frame(cx);

        assert_eq!(
            rendered.read(cx).list_state.logical_scroll_top(),
            top_before_click,
            "clicking a visible paragraph must not jump logical_scroll_top"
        );
        assert!(
            (f32::from(rendered.read(cx).scroll_offset().y) - f32::from(y_before_click)).abs()
                < 1.0,
            "clicking a visible paragraph must not jump scroll_offset: before={y_before_click:?}, after={:?}",
            rendered.read(cx).scroll_offset().y
        );

        // Press Enter twice (each changes total row count via `old_len != new_len`).
        let input = rendered.read(cx).input().clone();
        for suffix in ["\nFirst inserted line", "\nSecond inserted line"] {
            let next_val = format!("{}{suffix}", input.read(cx).value());
            let end_pos = crate::shared::text::line_and_column(&next_val, next_val.len());
            input.update(cx, |state, cx| {
                state.set_value(next_val, window, cx);
                state.set_cursor_position(
                    gpui_kit::component::input::Position::new(end_pos.0, end_pos.1),
                    window,
                    cx,
                );
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
            window.render_frame(cx);
            window.render_frame(cx);

            assert_eq!(
                rendered.read(cx).list_state.logical_scroll_top(),
                top_before_click,
                "inserting a newline in a scrolled document must not jump logical_scroll_top"
            );
            assert!(
                (f32::from(rendered.read(cx).scroll_offset().y) - f32::from(y_before_click)).abs()
                    < 1.0,
                "inserting a newline must not jump scroll_offset: before={y_before_click:?}, after={:?}",
                rendered.read(cx).scroll_offset().y
            );
        }

        // Merge backward (decreases row count via `old_len != new_len`).
        input.update(cx, |state, cx| {
            state.set_cursor_position(gpui_kit::component::input::Position::new(0, 0), window, cx);
        });
        let merged = rendered.update(cx, |r, cx| r.merge_backward(window, cx));
        assert!(merged, "expected merge_backward to succeed on inserted line");
        window.render_frame(cx);
        window.render_frame(cx);

        assert_eq!(
            rendered.read(cx).list_state.logical_scroll_top(),
            top_before_click,
            "merging lines with Backspace must not jump logical_scroll_top"
        );
    })
    .unwrap();

    // 2. Scroll into the middle of the tall soft-wrapped paragraph so
    //    `scroll_top.item_ix == tall_list_ix` with `offset_in_item > 0`, click
    //    inside it, and press Enter — `offset_in_item` must not reset to 0.
    cx.update_window(handle, |_, window, cx| {
        let tall_unit_idx = rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| {
                rendered.read(cx).text()[u.range.clone()].starts_with("TALL_PARAGRAPH_ANCHOR")
            })
            .expect("expected tall wrapped paragraph unit");
        let tall_list_ix = rendered
            .read(cx)
            .list_ix_for_unit(tall_unit_idx)
            .expect("expected list_ix for tall paragraph");

        rendered.update(cx, |r, cx| {
            r.list_state.scroll_to(gpui_kit::ListOffset {
                item_ix: tall_list_ix,
                offset_in_item: px(120.),
            });
            cx.notify();
        });
        window.render_frame(cx);

        let before_top = rendered.read(cx).list_state.logical_scroll_top();
        assert_eq!(before_top.item_ix, tall_list_ix);
        assert!(
            before_top.offset_in_item > px(100.),
            "expected non-zero offset_in_item inside tall wrapped paragraph, got {before_top:?}"
        );

        let vp = rendered.read(cx).list_state.viewport_bounds();
        let mid_pt = gpui_kit::point(vp.center().x, vp.top() + px(120.));

        rendered.update(cx, |r, cx| {
            r.edit_unit_at_point(tall_unit_idx, mid_pt, window, cx)
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let after_click_top = rendered.read(cx).list_state.logical_scroll_top();
        assert_eq!(
            after_click_top.item_ix, before_top.item_ix,
            "clicking inside a partially scrolled top block must not reset item_ix"
        );
        assert!(
            (f32::from(after_click_top.offset_in_item) - f32::from(before_top.offset_in_item))
                .abs()
                < 2.0,
            "clicking inside a partially scrolled top block must not reset offset_in_item: before={before_top:?}, after={after_click_top:?}"
        );

        // Insert a newline at the caret inside the partially scrolled top block.
        let input = rendered.read(cx).input().clone();
        let (val, caret) = {
            let st = input.read(cx);
            (st.value().to_string(), st.cursor())
        };
        let mut next_val = String::with_capacity(val.len() + 1);
        next_val.push_str(&val[..caret]);
        next_val.push('\n');
        next_val.push_str(&val[caret..]);
        let (line, col) = crate::shared::text::line_and_column(&next_val, caret + 1);
        input.update(cx, |state, cx| {
            state.set_value(next_val, window, cx);
            state.set_cursor_position(
                gpui_kit::component::input::Position::new(line, col),
                window,
                cx,
            );
        });
        rendered.update(cx, |r, cx| r.input_changed(window, cx));
        window.render_frame(cx);
        window.render_frame(cx);

        let after_enter_top = rendered.read(cx).list_state.logical_scroll_top();
        assert_eq!(
            after_enter_top.item_ix, before_top.item_ix,
            "pressing Enter inside a partially scrolled top block must not reset item_ix"
        );
        assert!(
            (f32::from(after_enter_top.offset_in_item) - f32::from(before_top.offset_in_item))
                .abs()
                < 2.0,
            "pressing Enter inside a partially scrolled top block must not reset offset_in_item: before={before_top:?}, after={after_enter_top:?}"
        );
    })
    .unwrap();
}

#[test]
fn live_preview_tokens_keep_list_prefixes_and_unfold_only_touched_inline_spans() {
    use super::live_tokens::build_live_preview_tokens;
    use crate::shared::rendered_markdown::split_live_units;

    // 1. Unordered list bullet stays rendered while caret is in body, unfolds on prefix.
    let line = "- Buy **milk** and [bread](https://example.com/bread) with `salt`";
    let units = split_live_units(line);
    let kind = &units[0].kind;

    let body_caret = build_live_preview_tokens(line, Some(kind), 2..2, &[], true);
    let ids: Vec<&str> = body_caret
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(
        ids,
        vec![
            "lp:bullet:0",
            "lp:bold",
            "lp:link:https://example.com/bread",
            "lp:code"
        ]
    );

    // Touching `**milk**` unfolds ONLY `**milk**`; bullet, link, and code stay folded.
    let bold_pos = line.find("**milk**").unwrap();
    let on_bold = build_live_preview_tokens(line, Some(kind), bold_pos..bold_pos, &[], true);
    let bold_ids: Vec<&str> = on_bold
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(
        bold_ids,
        vec![
            "lp:bullet:0",
            "lp:link:https://example.com/bread",
            "lp:code"
        ]
    );

    // Moving caret into `- ` prefix (`0..0` or `1..1`) unfolds ONLY the bullet.
    let on_prefix = build_live_preview_tokens(line, Some(kind), 0..0, &[], true);
    let prefix_ids: Vec<&str> = on_prefix
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(
        prefix_ids,
        vec!["lp:bold", "lp:link:https://example.com/bread", "lp:code"]
    );

    // 2. Premature markers without trailing space (`*`, `-`, `1.`, `>`) must NOT
    //    flash into bullet/number/quote tokens while typing `*italic*`, `---`, `1.5`.
    for bare in ["*", "-", "+", "1.", ">"] {
        let bare_kind = &split_live_units(bare)[0].kind;
        let bare_tokens =
            build_live_preview_tokens(bare, Some(bare_kind), bare.len()..bare.len(), &[], true);
        assert!(
            bare_tokens.tokens().is_empty(),
            "bare {bare:?} without trailing space must not fold into a prefix token"
        );
    }

    // 3. Task list (with checked-task strikethrough propagation), ordered list,
    //    nested quote, autolink, inline footnote, and Neovim extra_touched unfolding.
    let task_line = "  - [x] Ship **done** feature";
    let task_kind = &split_live_units(task_line)[0].kind;
    let task_tokens = build_live_preview_tokens(task_line, Some(task_kind), 8..8, &[], true);
    let task_ids: Vec<&str> = task_tokens
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(task_ids.len(), 2);
    assert!(task_ids[0].starts_with("lp:task:2:1:"));
    assert_eq!(task_ids[1], "lp:s:lp:bold");

    // Neovim Normal block cursor inside `0..8` (`6..7`) unfolds the task prefix.
    let nvim_prefix = build_live_preview_tokens(
        task_line,
        Some(task_kind),
        8..8,
        std::slice::from_ref(&(6..7)),
        true,
    );
    assert_eq!(
        nvim_prefix
            .tokens()
            .iter()
            .map(|s| s.token().id().as_ref())
            .collect::<Vec<_>>(),
        vec!["lp:s:lp:bold"]
    );

    let ol_line = "12. Numbered item";
    let ol_kind = &split_live_units(ol_line)[0].kind;
    let ol_tokens = build_live_preview_tokens(ol_line, Some(ol_kind), 4..4, &[], true);
    assert_eq!(ol_tokens.tokens()[0].token().id().as_ref(), "lp:ol:0:12.");

    let quote_line = ">> Nested quote";
    let quote_kind = &split_live_units(quote_line)[0].kind;
    let quote_tokens = build_live_preview_tokens(quote_line, Some(quote_kind), 3..3, &[], true);
    assert_eq!(quote_tokens.tokens()[0].token().id().as_ref(), "lp:quote:2");

    // 4. Long bold span (> 48 chars) collapses only delimiters so inner text soft-wraps,
    //    and nested spans (`**outer `code` bold**`) recurse to fold inner tokens too.
    let long_bold = "Start **this is a deliberately long bold sentence that should wrap naturally across lines** end";
    let long_kind = &split_live_units(long_bold)[0].kind;
    let long_tokens = build_live_preview_tokens(long_bold, Some(long_kind), 0..0, &[], true);
    let long_ids: Vec<&str> = long_tokens
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(long_ids, vec!["lp:hide", "lp:hide"]);

    let nested = "See **bold `code` end** and <https://refmd.io> ^[note]";
    let nested_kind = &split_live_units(nested)[0].kind;
    let nested_tokens = build_live_preview_tokens(nested, Some(nested_kind), 0..0, &[], true);
    let nested_ids: Vec<&str> = nested_tokens
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(
        nested_ids,
        vec![
            "lp:hide",
            "lp:code",
            "lp:hide",
            "lp:link:https://refmd.io",
            "lp:ifn"
        ]
    );

    // 5. Headings keep `# ` visible while still folding untouched inline spans.
    let heading = "## **Bold** heading";
    let heading_kind = &split_live_units(heading)[0].kind;
    let heading_tokens = build_live_preview_tokens(
        heading,
        Some(heading_kind),
        heading.len()..heading.len(),
        &[],
        true,
    );
    let heading_ids: Vec<&str> = heading_tokens
        .tokens()
        .iter()
        .map(|s| s.token().id().as_ref())
        .collect();
    assert_eq!(heading_ids, vec!["lp:bold"]);
}

#[cfg(feature = "desktop")]
#[gpui_kit::test]
fn live_preview_active_line_keeps_bullet_unfolds_on_caret_and_preserves_embed_preview(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let doc_text = "- First **bold** and [RefMD](https://refmd.io/very/long/documentation/path)\n\n  - [ ] Task item\n\n![[Embedded Note]]";
    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("LiveLP", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Live Preview Feel", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(900.), px(520.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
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

    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });

    let token_ids = |cx: &gpui_kit::App| -> Vec<String> {
        rendered
            .read(cx)
            .input()
            .read(cx)
            .tokens()
            .iter()
            .map(|s| s.token().id().to_string())
            .collect()
    };

    // 1. Edit the list item with caret at the start of body text (byte 2).
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            let range = r.units()[0].range.clone();
            r.edit_range_at(range, 2, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            token_ids(cx),
            vec![
                "lp:bullet:0",
                "lp:bold",
                "lp:link:https://refmd.io/very/long/documentation/path"
            ]
        );
    });

    // 2. Move caret into `**bold**`: observer unfolds ONLY `**bold**`; bullet & link stay folded.
    cx.update_window(handle, |_, _window, cx| {
        let input = rendered.read(cx).input().clone();
        let bold_at = input.read(cx).value().find("**bold**").unwrap();
        input.update(cx, |input, cx| {
            input.set_selected_range(bold_at..bold_at, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            token_ids(cx),
            vec![
                "lp:bullet:0",
                "lp:link:https://refmd.io/very/long/documentation/path"
            ]
        );
    });

    // 3. Simulate a real mouse click on the folded `[RefMD](https://...)` link token:
    //    must unfold the link, re-fold `**bold**`, and place the caret inside `"RefMD"`
    //    (NOT clamped to `range.end` or inside the URL).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let input = rendered.read(cx).input().clone();
        let link_range = input
            .read(cx)
            .tokens()
            .iter()
            .find(|s| s.token().id().starts_with("lp:link:"))
            .expect("expected folded link token")
            .range();
        let bounds = input
            .read(cx)
            .range_to_bounds(&link_range)
            .expect("expected painted bounds for link token");
        let click_pt = bounds.center();
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: click_pt,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: click_pt,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let input = rendered.read(cx).input().read(cx);
        let link_start = input.value().find("[RefMD]").unwrap();
        let caret = input.cursor();
        assert!(
            caret > link_start && caret <= link_start + "[RefMD".len(),
            "clicking folded link must place caret inside visible label `RefMD`, got caret={caret}, link_start={link_start}"
        );
        assert_eq!(token_ids(cx), vec!["lp:bullet:0", "lp:bold"]);
    });

    // 4. On `  - [ ] Task item`, pressing Left at `content_start` (byte 8) steps 1
    //    char into the prefix (byte 7, unfolding it) instead of jumping to byte 0;
    //    pressing Backspace at byte 8 clears the prefix token for single-char delete.
    cx.update_window(handle, |_, window, cx| {
        let task_idx = rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| rendered.read(cx).text()[u.range.clone()].contains("[ ] Task item"))
            .expect("expected task unit");
        let task_range = rendered.read(cx).units()[task_idx].range.clone();
        rendered.update(cx, |r, cx| {
            r.edit_range_at(task_range, 8, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        let handled_left =
            rendered.update(cx, |r, cx| r.handle_prefix_boundary_key("left", window, cx));
        assert!(handled_left);
        assert_eq!(rendered.read(cx).input().read(cx).cursor(), 7);
        assert!(rendered.read(cx).input().read(cx).tokens().is_empty());

        let input = rendered.read(cx).input().clone();
        input.update(cx, |st, cx| st.set_selected_range(8..8, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(rendered.read(cx).input().read(cx).tokens().len(), 1);
        let handled_bs = rendered.update(cx, |r, cx| {
            r.handle_prefix_boundary_key("backspace", window, cx)
        });
        assert!(
            !handled_bs,
            "backspace clears prefix token and lets Textarea delete 1 char"
        );
        assert!(rendered.read(cx).input().read(cx).tokens().is_empty());
    })
    .unwrap();

    // 5. Edit the `![[Embedded Note]]` unit: embed preview card remains mounted below input.
    cx.update_window(handle, |_, window, cx| {
        let embed_idx = rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| {
                matches!(
                    u.kind,
                    crate::shared::rendered_markdown::LiveUnitKind::Embed(_)
                )
            })
            .expect("expected embed unit");
        rendered.update(cx, |r, cx| r.edit_unit(embed_idx, true, window, cx));
        window.render_frame(cx);
        assert!(
            window.try_find("rendered-active-embed-preview").is_some(),
            "active embed line must keep its preview card rendered below the raw Markdown"
        );
    })
    .unwrap();

    // 6. Soft-wrapped paragraph keeps identical row height when transitioning
    //    between inactive rendered `StyledText` and active `Textarea` (no 10px
    //    `RIGHT_MARGIN` wrap-width mismatch), and vertical `Up`/`Down` steps
    //    through visual wrapped rows instead of skipping the whole paragraph.
    let wrapped_para = (0..32)
        .map(|i| format!("wrapped-word-{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let wrapped_doc = format!("{wrapped_para}\n\n- Below list item");
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |r, cx| {
            r.set_display_mode(super::DisplayMode::LivePreview, cx);
            r.clear_editing(cx);
        });
        workbench.update(cx, |wb, cx| {
            wb.active_tab().unwrap().editor.update(cx, |ed, cx| {
                ed.replace_text(wrapped_doc.clone(), window, cx)
            });
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);

        let inactive_bounds = rendered
            .read(cx)
            .unit_hits
            .borrow()
            .first()
            .map(|h| h.bounds)
            .expect("expected inactive wrapped paragraph bounds");
        assert!(
            inactive_bounds.size.height > px(50.),
            "expected paragraph to wrap across multiple lines, got {:?}",
            inactive_bounds.size.height
        );

        rendered.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
        window.render_frame(cx);
        window.render_frame(cx);

        let active_bounds = rendered
            .read(cx)
            .unit_hits
            .borrow()
            .first()
            .map(|h| h.bounds)
            .expect("expected active wrapped paragraph bounds");
        assert!(
            (f32::from(active_bounds.size.height) - f32::from(inactive_bounds.size.height)).abs()
                < 1.0,
            "wrapped paragraph height must not twitch on focus: inactive={:?}, active={:?}",
            inactive_bounds.size.height,
            active_bounds.size.height
        );

        // Down on visual row 0 of a multi-row wrapped paragraph must NOT jump
        // to the next unit — it returns `false` so Textarea moves to visual row 1.
        let jumped = rendered.update(cx, |r, cx| r.navigate(false, window, cx));
        assert!(
            !jumped,
            "Down on first visual row of wrapped paragraph must step inside paragraph, not jump to next unit"
        );

        // Moving Up from `- Below list item` into the wrapped paragraph above
        // must land on the LAST visual wrapped row (past row 0), not visual row 0.
        let list_idx = rendered.read(cx).units().len() - 1;
        rendered.update(cx, |r, cx| r.edit_unit(list_idx, true, window, cx));
        window.render_frame(cx);
        // Smart Home on `- Below list item` moves to byte 2 (keeping bullet).
        let smart_home = rendered.update(cx, |r, cx| {
            r.handle_prefix_boundary_key("home", window, cx)
        });
        assert!(smart_home);
        assert_eq!(rendered.read(cx).input().read(cx).cursor(), 2);

        // Step Up across the blank line into the bottom visual row of wrapped_para.
        assert!(rendered.update(cx, |r, cx| r.navigate(true, window, cx)));
        window.render_frame(cx);
        assert!(rendered.update(cx, |r, cx| r.navigate(true, window, cx)));
        window.render_frame(cx);
        let input = rendered.read(cx).input().read(cx);
        let row = input
            .display_map()
            .offset_to_display_row(input.cursor(), false);
        assert!(
            row > 0,
            "Up into a wrapped paragraph must land on its last visual row, got display_row={row}"
        );
    })
    .unwrap();

    // 7. Switching to Source Mode clears all Live Preview tokens.
    cx.update_window(handle, |_, _window, cx| {
        rendered.update(cx, |r, cx| {
            r.set_display_mode(super::DisplayMode::Source, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(
            rendered.read(cx).input().read(cx).tokens().is_empty(),
            "Source mode must clear Live Preview tokens"
        );
    });
}

#[gpui_kit::test]
fn cursor_navigation_parity_doc_edge_page_word_list_x_folds_and_nvim_display(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use crate::shared::nvim::{DisplayMotion, DisplayMotionRequest, NvimMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let wrapped = "Wrapped paragraph content that is intentionally long enough to span multiple visual lines inside the rendered editor viewport so gk and Up land on the bottom visual row.";
    let doc_text = format!(
        "# Folded Section\nHidden child line\n# Second Section\n\nParagraph start\n- List item\n  - Nested item\n\n{wrapped}\nAfter wrapped\nLine 10\nLine 11\nLine 12\nLast line"
    );

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("NavParity", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "Cursor Parity", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, &doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(560.), px(420.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_open_mode(OpenMode::Rendered, cx);
            wb.open_document(ItemId::from(doc), window, cx);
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

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // 1. Document-edge jump (Ctrl+End / Ctrl+Home) and PageUp / PageDown.
        rendered.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
        window.render_frame(cx);
        assert!(rendered.update(cx, |r, cx| r.navigate_document_edge(false, false, window, cx)));
        window.render_frame(cx);
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "Last line");

        assert!(rendered.update(cx, |r, cx| r.navigate_document_edge(true, false, window, cx)));
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Folded Section"
        );

        assert!(rendered.update(cx, |r, cx| r.navigate_page(false, false, window, cx)));
        window.render_frame(cx);
        assert_ne!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Folded Section",
            "PageDown must advance to a later unit"
        );

        // 2. List-relative X adjustment: Up from `- List item` at content_start (byte 2)
        // lands at offset 0 of `Paragraph start`, and Down from `Paragraph start` at 0
        // lands at content_start of `- List item` without unfolding `- `.
        let list_idx = rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| &rendered.read(cx).text()[u.range.clone()] == "- List item")
            .unwrap();
        rendered.update(cx, |r, cx| {
            let range = r.units()[list_idx].range.clone();
            r.edit_range_at(range, 2, window, cx);
        });
        window.render_frame(cx);
        assert!(rendered.update(cx, |r, cx| r.navigate(true, window, cx)));
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "Paragraph start"
        );
        assert_eq!(
            rendered.read(cx).input().read(cx).cursor(),
            0,
            "Up from list content_start must land at column 0 of plain paragraph"
        );

        // 3. Cross-line word movement (Ctrl+Left at offset 0 crosses to prev unit's end;
        // Ctrl+Right at end crosses to next unit's content_start).
        assert!(rendered.update(cx, |r, cx| r.navigate_word(true, false, window, cx)));
        window.render_frame(cx);
        assert_eq!(rendered.read(cx).input().read(cx).value().as_ref(), "");
        assert!(rendered.update(cx, |r, cx| r.navigate_word(false, false, window, cx)));
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "Paragraph start"
        );

        // 4. Non-empty selection + Up collapses to selection start.
        rendered.update(cx, |r, cx| {
            r.input()
                .update(cx, |input, cx| input.set_selected_range(2..9, cx));
        });
        assert!(rendered.update(cx, |r, cx| r.navigate(true, window, cx)));
        assert_eq!(rendered.read(cx).input().read(cx).selected_range(), 2..2);

        // 5. Folded heading skip on Down.
        rendered.update(cx, |r, cx| {
            r.folded_starts.insert(0);
            r.edit_unit(0, false, window, cx);
        });
        window.render_frame(cx);
        assert!(rendered.update(cx, |r, cx| r.navigate(false, window, cx)));
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "# Second Section",
            "Down from folded heading must skip hidden child lines and land on next heading"
        );
        rendered.update(cx, |r, cx| {
            r.folded_starts.clear();
            cx.notify();
        });
        window.render_frame(cx);

        // 6. Neovim display motions: H/M/L resolve across viewport (`unit_hits`),
        // and `gk` from `After wrapped` lands on the last visual row of `wrapped`.
        let after_idx = rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| &rendered.read(cx).text()[u.range.clone()] == "After wrapped")
            .unwrap();
        rendered.update(cx, |r, cx| r.edit_unit(after_idx, false, window, cx));
        window.render_frame(cx);
        window.render_frame(cx);

        let mut anchor = None;
        let top_pos = rendered.read(cx).resolve_nvim_display_motion(
            &DisplayMotionRequest {
                msgid: 1,
                motion: DisplayMotion::ViewportTop,
                count: 1,
                line: after_idx,
                col: 0,
                mode: NvimMode::Normal,
            },
            &mut anchor,
            cx,
        );
        let bottom_pos = rendered.read(cx).resolve_nvim_display_motion(
            &DisplayMotionRequest {
                msgid: 2,
                motion: DisplayMotion::ViewportBottom,
                count: 1,
                line: after_idx,
                col: 0,
                mode: NvimMode::Normal,
            },
            &mut anchor,
            cx,
        );
        assert!(
            top_pos.is_some() && bottom_pos.is_some() && top_pos.unwrap().0 < bottom_pos.unwrap().0,
            "H and L must resolve to different viewport lines: top={top_pos:?}, bottom={bottom_pos:?}"
        );

        let gk_pos = rendered.read(cx).resolve_nvim_display_motion(
            &DisplayMotionRequest {
                msgid: 3,
                motion: DisplayMotion::Up,
                count: 1,
                line: after_idx,
                col: 0,
                mode: NvimMode::Normal,
            },
            &mut anchor,
            cx,
        );
        assert!(
            gk_pos.is_some_and(|(l, c)| l == after_idx - 1 && c > 20),
            "gk into wrapped paragraph above must land on its last visual row (col > 20), got {gk_pos:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn wrapped_list_hanging_indent_and_nested_list_click_do_not_shift(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::shared::layout::OpenMode;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
    use refmd_engine::document::KIND_MARKDOWN;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let doc_text = "- Wrapped list item that is long enough to wrap across multiple lines so line two must keep its hanging indent without twitching when focused.\n    - Nested list item\n    - ";

    let (backend, engine) = crate::desktop::tests::local_backend();
    let ws = engine
        .lock()
        .unwrap()
        .create_workspace("ListWrap", 2)
        .unwrap();
    backend.changed();
    let doc = {
        let mut eng = engine.lock().unwrap();
        let d = eng
            .create_document(ws, "List Wrap Parity", KIND_MARKDOWN, None, 3)
            .unwrap();
        eng.set_document_text(ws, d, doc_text, 3).unwrap();
        d
    };
    backend.changed();

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(460.), px(420.)),
        ))),
        ..Default::default()
    };
    let (handle, workbench) = {
        let b = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| crate::desktop::workbench::Workbench::new(b, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_open_mode(OpenMode::Rendered, cx);
            wb.open_document(ItemId::from(doc), window, cx);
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

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // 1. Measure inactive wrapped list item height and text left X.
        let (inactive_bounds, inactive_text_left) = {
            let hits = rendered.read(cx).unit_hits.borrow();
            let h = hits.first().expect("expected wrapped list unit hit");
            let text_left = h
                .segments
                .first()
                .map(|s| s.layout.bounds().left())
                .unwrap_or(h.bounds.left());
            (h.bounds, text_left)
        };
        assert!(
            inactive_bounds.size.height > px(40.),
            "list item must wrap across multiple lines, got {:?}",
            inactive_bounds.size.height
        );

        // Focus the wrapped list item at content_start (byte 2).
        rendered.update(cx, |r, cx| {
            let range = r.units()[0].range.clone();
            r.edit_range_at(range, 2, window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let active_bounds = rendered
            .read(cx)
            .unit_hits
            .borrow()
            .first()
            .map(|h| h.bounds)
            .expect("expected active wrapped list bounds");
        let active_text_left = rendered
            .read(cx)
            .input()
            .read(cx)
            .text_bounds()
            .expect("active text_bounds")
            .left();
        assert!(
            (f32::from(active_bounds.size.height) - f32::from(inactive_bounds.size.height)).abs()
                < 1.0,
            "wrapped list height must not twitch on focus: inactive={:?}, active={:?}",
            inactive_bounds.size.height,
            active_bounds.size.height
        );
        assert!(
            (f32::from(active_text_left) - f32::from(inactive_text_left)).abs() <= 2.0,
            "wrapped list line-2 hanging indent left X must match inactive text left X: inactive={:?}, active={:?}",
            inactive_text_left,
            active_text_left
        );

        // 2. Clicking the indent margin of `    - Nested list item` must keep
        // the prefix folded (`cursor == 6`) and preserve nested indentation.
        let nested_hit = rendered
            .read(cx)
            .unit_hits
            .borrow()
            .get(1)
            .map(|h| (h.bounds, h.segments.first().map(|s| s.layout.bounds().left())))
            .expect("expected nested list hit");
        let nested_inactive_left = nested_hit.1.expect("nested list segment left");
        let click_in_indent = point(nested_hit.0.left() + px(4.), nested_hit.0.center().y);
        rendered.update(cx, |r, cx| {
            r.edit_unit_at_point(1, click_in_indent, window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).cursor(),
            6,
            "clicking nested list indent margin must land at content_start (6)"
        );
        let nested_active_left = rendered
            .read(cx)
            .input()
            .read(cx)
            .text_bounds()
            .expect("nested active text_bounds")
            .left();
        assert!(
            (f32::from(nested_active_left) - f32::from(nested_inactive_left)).abs() <= 2.0,
            "nested list must not jump to start of line on click: inactive={:?}, active={:?}",
            nested_inactive_left,
            nested_active_left
        );

        // 3. Clicking an empty nested list item `    - ` must also keep the
        // prefix folded (`cursor == 6`) instead of dropping to column 0.
        let empty_nested_bounds = rendered
            .read(cx)
            .unit_hits
            .borrow()
            .get(2)
            .map(|h| h.bounds)
            .expect("expected empty nested list hit");
        rendered.update(cx, |r, cx| {
            r.edit_unit_at_point(2, empty_nested_bounds.center(), window, cx);
        });
        window.render_frame(cx);
        assert_eq!(
            rendered.read(cx).input().read(cx).cursor(),
            6,
            "clicking empty nested list item must land at content_start (6)"
        );
    })
    .unwrap();
}
