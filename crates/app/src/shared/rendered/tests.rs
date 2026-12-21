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
