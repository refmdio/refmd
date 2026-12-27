//! Property-based, structural-mutation, and BVA tests for `refmd-markdown`.

use std::collections::BTreeMap;

use proptest::prelude::*;
use refmd_markdown::front_matter::{
    self, PropertyType, PropertyValue, apply_edit, emit_str, parse_model, remove, rename,
};
#[cfg(feature = "html")]
use refmd_markdown::fuzz::fuzz_render_publication;
use refmd_markdown::fuzz::{
    fuzz_front_matter, fuzz_front_matter_edits, fuzz_media, fuzz_outline_and_syntax,
    fuzz_references,
};

fn arb_property_type() -> impl Strategy<Value = PropertyType> {
    prop_oneof![
        Just(PropertyType::Text),
        Just(PropertyType::Number),
        Just(PropertyType::Checkbox),
        Just(PropertyType::Date),
        Just(PropertyType::DateTime),
        Just(PropertyType::List),
        Just(PropertyType::Tags),
        Just(PropertyType::Aliases),
    ]
}

fn arb_line_ending() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just("\n"), Just("\r\n")]
}

/// EC1: Structured multi-line Markdown document with YAML front matter,
/// GFM tables, fenced code blocks, wikilinks, tags, and task lists.
fn arb_structured_markdown() -> impl Strategy<Value = String> {
    (
        arb_line_ending(),
        "[a-zA-Z0-9 _-]{1,24}",
        prop::collection::vec("[a-z0-9_-]{1,12}", 0..4),
        "[a-zA-Z0-9 _-]{1,24}",
        "(?s).{0,128}",
    )
        .prop_map(|(eol, title, tags, link, body)| {
            let tag_lines = tags
                .iter()
                .map(|t| format!("  - {t}{eol}"))
                .collect::<String>();
            format!(
                "---{eol}\
                 title: {title}{eol}\
                 tags:{eol}\
                 {tag_lines}\
                 draft: false{eol}\
                 ---{eol}\
                 # {title}{eol}{eol}\
                 | Col A | Col B |{eol}\
                 | ----- | ----- |{eol}\
                 | 1     | 2     |{eol}{eol}\
                 - [x] Done #tag-one{eol}\
                 - [ ] Todo [[{link}|Alias]] ^blk-1{eol}{eol}\
                 ```rust{eol}\
                 fn demo() {{ let _ = \"{title}\"; }}{eol}\
                 ```{eol}\
                 {body}"
            )
        })
}

fn mutate_str(seed: &str, op: u8, pos: usize) -> String {
    let mut chars: Vec<char> = seed.chars().collect();
    if chars.is_empty() {
        return "\n".into();
    }
    let idx = pos % chars.len();
    match op % 4 {
        0 => {
            chars.truncate(idx);
        }
        1 => {
            chars.insert(idx, '\n');
        }
        2 => {
            chars[idx] = match (op >> 2) % 4 {
                0 => '\r',
                1 => '-',
                2 => '`',
                _ => '\0',
            };
        }
        _ => {
            chars.remove(idx);
        }
    }
    chars.into_iter().collect()
}

#[test]
fn markdown_parsers_handle_empty_1b_truncated_and_crlf_boundaries() {
    for sample in [
        "",
        "-",
        "---",
        "---\n",
        "---\r\n",
        "---\n---\n",
        "---\r\nkey: val\r\n---\r\n# H1\r\n",
        "---\nkey: val\n--",
        "####### Not a heading\n# Heading 1\n###### Heading 6\n",
        "```\nunclosed fence\n- [ ] task inside fence\n",
    ] {
        fuzz_front_matter(sample);
        fuzz_references(sample, sample.len() / 2);
        fuzz_outline_and_syntax(sample, 3);
        #[cfg(feature = "html")]
        fuzz_render_publication(sample);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC1 + EC2: Structured multi-line documents (LF & CRLF) and mutations.
    #[test]
    fn structured_multiline_markdown_preserves_parse_and_render_invariants(
        doc in arb_structured_markdown(),
        op in any::<u8>(),
        pos in any::<usize>(),
    ) {
        fuzz_front_matter(&doc);
        fuzz_references(&doc, doc.len() / 2);
        fuzz_outline_and_syntax(&doc, 3);
        #[cfg(feature = "html")]
        fuzz_render_publication(&doc);

        let mutated = mutate_str(&doc, op, pos);
        fuzz_front_matter(&mutated);
        fuzz_references(&mutated, mutated.len() / 2);
        fuzz_outline_and_syntax(&mutated, 3);
        #[cfg(feature = "html")]
        fuzz_render_publication(&mutated);
    }

    // EC4: Arbitrary multi-line Unicode (`(?s)` matches `\n`).
    #[test]
    fn front_matter_parsers_never_panic_on_arbitrary_multiline_text(doc in "(?s).{0,512}") {
        fuzz_front_matter(&doc);
    }

    #[test]
    fn front_matter_edit_helpers_never_panic_on_arbitrary_multiline_text(
        doc in "(?s).{0,256}",
        key in "[a-zA-Z0-9_-]{1,24}",
        new_key in "[a-zA-Z0-9_-]{1,24}",
        raw_val in "(?s).{0,64}",
        prop_type in arb_property_type(),
        target_type in arb_property_type(),
        eol in arb_line_ending(),
    ) {
        fuzz_front_matter_edits(&doc, &key, &new_key, &raw_val, prop_type, target_type);

        // Structured multi-line front matter round-trip & edit probe.
        let safe_val = emit_str(&raw_val);
        let structured = format!("---{eol}{key}: {safe_val}{eol}---{eol}{doc}");
        let overrides = BTreeMap::new();
        let _ = parse_model(&structured, &overrides);
        if let Some(te) = rename(&structured, &key, &new_key) {
            let _ = apply_edit(&structured, &te);
        }
        if let Some(te) = remove(&structured, &key) {
            let _ = apply_edit(&structured, &te);
        }
        let _ = front_matter::add(&doc, &key, PropertyType::Text, &PropertyValue::Text(raw_val));
    }

    #[test]
    fn references_outline_and_media_scanners_never_panic_on_multiline_text(
        text in "(?s).{0,512}",
        offset in 0usize..512,
        tick_count in 1usize..6,
        name in "(?s).{0,128}",
    ) {
        fuzz_references(&text, offset);
        fuzz_outline_and_syntax(&text, tick_count);
        fuzz_media(&name);
    }
}

#[cfg(feature = "html")]
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn render_publication_omits_scripts_and_unsafe_links_across_multiline_inputs(
        md in "(?s).{0,512}",
        payload in "[a-zA-Z0-9_]{1,32}",
    ) {
        fuzz_render_publication(&md);
        let adversarial = format!(
            "{md}\n\n<script>{payload}</script>\n\n[click](javascript:{payload})\n\n[vb](vbscript:{payload})\n"
        );
        fuzz_render_publication(&adversarial);
    }
}
