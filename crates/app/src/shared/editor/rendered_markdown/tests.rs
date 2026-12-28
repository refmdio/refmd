use super::*;

#[test]
fn classifies_active_block_styles() {
    assert_eq!(active_block_style("# Title"), ActiveBlockStyle::Heading(1));
    assert_eq!(
        active_block_style("### Subheading"),
        ActiveBlockStyle::Heading(3)
    );
    assert_eq!(active_block_style("#tag"), ActiveBlockStyle::Body);
    assert_eq!(
        active_block_style("```rust\nfn main() {}\n```"),
        ActiveBlockStyle::Code
    );
    assert_eq!(active_block_style("> quoted"), ActiveBlockStyle::Quote);
    assert_eq!(
        active_block_style("| a | b |\n|---|---|\n| 1 | 2 |"),
        ActiveBlockStyle::Table
    );
    assert_eq!(
        active_block_style("plain paragraph"),
        ActiveBlockStyle::Body
    );
}

#[test]
fn toggles_inline_formatting_wrappers() {
    let (wrapped, sel) = toggle_inline_format("hello world", 6..11, "**");
    assert_eq!(wrapped, "hello **world**");
    assert_eq!(sel, 8..13);

    let (unwrapped, sel) = toggle_inline_format(&wrapped, sel, "**");
    assert_eq!(unwrapped, "hello world");
    assert_eq!(sel, 6..11);

    let (empty_pair, sel) = toggle_inline_format("hello ", 6..6, "`");
    assert_eq!(empty_pair, "hello ``");
    assert_eq!(sel, 7..7);
}

#[test]
fn splits_line_native_live_units_preserving_blank_lines() {
    let doc = "# Title\n\nPara line 1\nPara line 2\n\n- one\n- [x] done\n\n> q1\n> q2\n\n```rust\nfn a() {}\n\nfn b() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---";
    let units = split_live_units(doc);
    let summary: Vec<(&str, &str)> = units
        .iter()
        .map(|u| {
            let kind = match &u.kind {
                LiveUnitKind::Blank => "blank",
                LiveUnitKind::Heading(_) => "heading",
                LiveUnitKind::ListItem { task: Some(_), .. } => "task",
                LiveUnitKind::ListItem { .. } => "list",
                LiveUnitKind::Quote { .. } => "quote",
                LiveUnitKind::Rule => "rule",
                LiveUnitKind::Paragraph => "para",
                LiveUnitKind::FrontMatter => "frontmatter",
                LiveUnitKind::FrontMatterLine { .. } => "frontmatter-line",
                LiveUnitKind::CodeFenceOpen { .. } => "code-open",
                LiveUnitKind::CodeLine { .. } => "code-line",
                LiveUnitKind::CodeFenceClose { .. } => "code-close",
                LiveUnitKind::Code { .. } => "code",
                LiveUnitKind::MathBlock => "math",
                LiveUnitKind::Callout { .. } => "callout",
                LiveUnitKind::FootnoteDef { .. } => "footnote-def",
                LiveUnitKind::Embed(_) => "embed",
                LiveUnitKind::Image(_) => "image",
                LiveUnitKind::Table => "table",
                LiveUnitKind::TableLine => "table-line",
            };
            (kind, &doc[u.range.clone()])
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("heading", "# Title"),
            ("blank", ""),
            ("para", "Para line 1"),
            ("para", "Para line 2"),
            ("blank", ""),
            ("list", "- one"),
            ("task", "- [x] done"),
            ("blank", ""),
            ("quote", "> q1"),
            ("quote", "> q2"),
            ("blank", ""),
            ("code-open", "```rust"),
            ("code-line", "fn a() {}"),
            ("code-line", ""),
            ("code-line", "fn b() {}"),
            ("code-close", "```"),
            ("blank", ""),
            ("table", "| a | b |\n|---|---|\n| 1 | 2 |"),
            ("blank", ""),
            ("rule", "---"),
        ]
    );
}

#[test]
fn parses_edits_and_serializes_gfm_tables() {
    let src = "| Name | Score |\n| :--- | ---: |\n| Alice | 10 |\n| Bob | 20 |";
    let mut table = parse_gfm_table(src).expect("should parse GFM table");
    assert_eq!(table.col_count(), 2);
    assert_eq!(table.row_count(), 3);
    assert_eq!(table.alignments, vec![TableAlign::Left, TableAlign::Right]);
    assert_eq!(table.cell(0, 0), "Name");
    assert_eq!(table.cell(2, 1), "20");

    table.set_cell(1, 1, "15".into());
    let new_row = table.add_row(None);
    assert_eq!(new_row, 3);
    table.set_cell(new_row, 0, "Cara".into());
    table.set_cell(new_row, 1, "30".into());
    let new_col = table.add_col();
    assert_eq!(new_col, 2);
    table.set_cell(0, new_col, "Note".into());
    table.set_align(new_col, TableAlign::Center);
    assert_eq!(
        table.to_markdown(),
        "| Name | Score | Note |\n| :--- | ---: | :---: |\n| Alice | 15 |  |\n| Bob | 20 |  |\n| Cara | 30 |  |"
    );
    assert!(table.delete_col(2));
    assert!(table.delete_row(3));
    assert!(!table.delete_row(0));

    // Reorder rows and columns.
    assert!(table.move_row(1, 2));
    assert_eq!(table.cell(1, 0), "Bob");
    assert_eq!(table.cell(2, 0), "Alice");
    assert!(table.move_col(0, 1));
    assert_eq!(table.cell(0, 0), "Score");
    assert_eq!(table.cell(0, 1), "Name");
    assert_eq!(table.alignments, vec![TableAlign::Right, TableAlign::Left]);
    assert_eq!(table.insert_row(0), 1);
    assert_eq!(table.insert_col(0), 0);
    assert_eq!(table.col_count(), 3);
    assert_eq!(table.row_count(), 4);
}

#[gpui_kit::test]
fn renders_nested_inline_highlight_comment_footnotes_and_block_id(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        // Nested bold + italic + inline code + link.
        let nested = render_inline_styled("***bi*** and **bold `code` [lnk](https://a.b)**", cx);
        assert_eq!(nested.text, "bi and bold code lnk");
        assert_eq!(nested.links.len(), 1);
        assert_eq!(nested.links[0].1, "https://a.b");
        // Highlights must be strictly non-overlapping and sorted.
        for pair in nested.highlights.windows(2) {
            assert!(
                pair[0].0.end <= pair[1].0.start,
                "overlapping highlights: {pair:?}"
            );
        }
        let bi_style = nested
            .highlights
            .iter()
            .find(|(r, _)| r.start == 0 && r.end == 2)
            .expect("bold-italic span")
            .1;
        assert_eq!(bi_style.font_weight, Some(FontWeight::BOLD));
        assert_eq!(bi_style.font_style, Some(FontStyle::Italic));

        // Highlight ==text== and hidden %%comment%%.
        let hl = render_inline_styled("a ==mark== %%secret%% b", cx);
        assert_eq!(hl.text, "a mark  b");
        assert!(
            hl.highlights
                .iter()
                .any(|(r, s)| &hl.text[r.clone()] == "mark" && s.background_color.is_some())
        );

        // Footnote reference, inline footnote, inline math, and trailing ^block-id.
        let fn_line = render_inline_styled("text[^1] ^[note] $x^2$ ^my-block", cx);
        assert_eq!(fn_line.text, "text[1] (note) x^2 ^my-block");
        assert_eq!(fn_line.links.len(), 1);
        assert_eq!(fn_line.links[0].1, "#fn:1");

        // Inline tags (ASCII, nested, Japanese, after full-width colon) are
        // clickable `#tag:` links; pure numbers like `#123` are not tags.
        let tags_line =
            render_inline_styled("タグ：#tutorial See #work/q4 and　#メモ and #123", cx);
        let tag_urls: Vec<&str> = tags_line.links.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(tag_urls, vec!["#tag:tutorial", "#tag:work/q4", "#tag:メモ"]);
    });
}

#[test]
fn splits_callouts_math_blocks_and_footnote_defs() {
    let doc = "> [!warning]- Watch out\n> Line 1\n> Line 2\n\n$$\na^2 + b^2 = c^2\n$$\n\n[^1]: Footnote body";
    let units = split_live_units(doc);
    assert_eq!(units.len(), 5);
    assert_eq!(
        units[0].kind,
        LiveUnitKind::Callout {
            kind: "warning".into(),
            title: "Watch out".into(),
            foldable: Some(false),
        }
    );
    assert_eq!(
        callout_body_lines(&doc[units[0].range.clone()]),
        vec!["Line 1", "Line 2"]
    );
    assert_eq!(units[2].kind, LiveUnitKind::MathBlock);
    assert_eq!(
        math_block_body(&doc[units[2].range.clone()]),
        "a^2 + b^2 = c^2"
    );
    assert_eq!(
        units[4].kind,
        LiveUnitKind::FootnoteDef {
            id: "1".into(),
            content_start: 6,
        }
    );
}

#[test]
fn prepare_markdown_for_text_view_handles_tags_highlights_comments_and_block_ids() {
    let src = "See ==marked== and #work/q4 and #123 %%hidden%% ^blk-1\n```\n==raw== #notag %%keep%%\n```\nInline `==code== #notag` and **#boldtag**";
    let prep = prepare_markdown_for_text_view(src, true);

    assert!(
        prep.markdown
            .contains("See marked and [#work/q4](#tag:work/q4) and #123")
    );
    assert!(!prep.markdown.contains("%%hidden%%"));
    assert!(!prep.markdown.contains("^blk-1"));
    assert!(prep.markdown.contains("==raw== #notag %%keep%%"));
    assert!(prep.markdown.contains("`==code== #notag`"));
    assert!(prep.markdown.contains("**[#boldtag](#tag:boldtag)**"));

    let hl_texts: Vec<&str> = prep
        .highlight_ranges
        .iter()
        .map(|r| &prep.markdown[r.clone()])
        .collect();
    assert_eq!(hl_texts, vec!["marked"]);

    let tag_texts: Vec<&str> = prep
        .tag_ranges
        .iter()
        .map(|r| &prep.markdown[r.clone()])
        .collect();
    assert_eq!(tag_texts, vec!["#work/q4", "#boldtag"]);

    // Verify comment offset mapping across rewritten tags/highlights/comments
    // and verify `> [!callout]` blocks pass through untouched.
    let src2 =
        "Intro #tag ==hl== %%skip%%\nTarget word here\n> [!note] Title #ctag\n> Body ==keep==";
    let prep2 = prepare_markdown_for_text_view(src2, true);
    let target_start = src2.find("Target word").unwrap();
    let target_end = target_start + "Target word".len();
    let mapped = prep2.map_byte_range(target_start..target_end);
    assert_eq!(&prep2.markdown[mapped], "Target word");
    assert!(prep2.markdown.contains("> [!note] Title #ctag"));
    assert!(prep2.markdown.contains("> Body ==keep=="));

    // Verify inline `$math$` hex-link rewriting and single/multi-line `$$...$$`
    // display math block normalization.
    let src3 = "Area $a^2 + b^2$ ok\n$$E = mc^2$$\n$$\n\\sum_{i=1}^n i\n$$\nAfter math";
    let prep3 = prepare_markdown_for_text_view(src3, true);
    assert!(prep3.markdown.contains("](#math:"));
    assert!(prep3.markdown.contains("```math\nE = mc^2\n```"));
    assert!(prep3.markdown.contains("```math\n\\sum_{i=1}^n i\n```"));
    let after_start = src3.find("After math").unwrap();
    let after_end = after_start + "After math".len();
    assert_eq!(
        &prep3.markdown[prep3.map_byte_range(after_start..after_end)],
        "After math"
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    #[test]
    fn rendered_markdown_units_and_table_never_panic_multiline(
        md in "(?s).{0,512}",
    ) {
        let units = split_live_units(&md);
        for u in &units {
            proptest::prop_assert!(u.range.start <= u.range.end && u.range.end <= md.len());
            proptest::prop_assert!(md.is_char_boundary(u.range.start));
            proptest::prop_assert!(md.is_char_boundary(u.range.end));
        }
        if let Some(table) = parse_gfm_table(&md) {
            let rendered = table.to_markdown();
            let _ = parse_gfm_table(&rendered);
        }
    }
}
