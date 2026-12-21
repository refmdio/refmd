use std::collections::BTreeMap;

use proptest::prelude::*;
use refmd_markdown::front_matter::{
    self, PropertyType, PropertyValue, add, apply_edit, coerce, emit_key, emit_str, end, mask, of,
    parse, parse_model, remove, rename, retype_value, set_value, split,
};
use refmd_markdown::media::{extension, media_type};
use refmd_markdown::outline::{headings, tasks};
use refmd_markdown::references::{
    block_ids, embeds, inline_tag_spans, inline_tags, parse_embed_line, parse_image_line,
    parse_size_spec, parse_wiki_target, split_alt_size, tag_at,
};
use refmd_markdown::syntax::{
    fence_marker, find_closing_ticks, heading_level, map_outside_code, split_trailing_block_id,
    update_fence,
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn front_matter_parsers_never_panic(doc in ".{0,512}") {
        let (front, body) = split(&doc);
        let _ = end(&doc);
        let masked = mask(&doc);
        prop_assert_eq!(masked.len(), doc.len());
        let _ = of(&doc);
        if let Some(fm) = front {
            let _ = parse(fm);
        }
        let _ = parse(&doc);
        let _ = parse(body);
        let _ = parse_model(&doc, &BTreeMap::new());
    }

    #[test]
    fn front_matter_edit_helpers_never_panic(
        doc in ".{0,256}",
        key in ".{0,32}",
        new_key in ".{0,32}",
        raw_val in ".{0,64}",
        prop_type in arb_property_type(),
        target_type in arb_property_type(),
    ) {
        let _ = emit_key(&key);
        let _ = emit_str(&raw_val);
        let value = coerce(prop_type, &raw_val)
            .unwrap_or_else(|| PropertyValue::Text(raw_val.clone()));
        let _ = retype_value(&value, target_type);

        let overrides = BTreeMap::new();
        if let Some(te) = set_value(&doc, &key, prop_type, &value, &overrides) {
            let _ = apply_edit(&doc, &te);
        }
        if let Some(te) = rename(&doc, &key, &new_key) {
            let _ = apply_edit(&doc, &te);
        }
        if let Some(te) = remove(&doc, &key) {
            let _ = apply_edit(&doc, &te);
        }
        if let Some(te) = add(&doc, &key, prop_type, &value) {
            let _ = apply_edit(&doc, &te);
        }

        // Also test with a structured front matter header.
        let structured = format!("---\n{key}: {raw_val}\n---\n{doc}");
        let _ = front_matter::parse_model(&structured, &overrides);
        if let Some(te) = rename(&structured, &key, &new_key) {
            let _ = apply_edit(&structured, &te);
        }
        if let Some(te) = remove(&structured, &key) {
            let _ = apply_edit(&structured, &te);
        }
    }

    #[test]
    fn references_parsers_never_panic(
        text in ".{0,512}",
        offset in 0usize..512,
    ) {
        let _ = parse_wiki_target(&text);
        let _ = parse_embed_line(&text);
        let _ = parse_image_line(&text);
        let _ = split_alt_size(&text);
        let _ = parse_size_spec(&text);
        let spans = inline_tag_spans(&text);
        for (range, _) in &spans {
            prop_assert!(range.start <= range.end && range.end <= text.len());
            prop_assert!(text.is_char_boundary(range.start));
            prop_assert!(text.is_char_boundary(range.end));
        }
        let _ = inline_tags(&text);
        let _ = tag_at(&text, offset.min(text.len()));
        let _ = embeds(&text);
        let _ = block_ids(&text);
    }

    #[test]
    fn outline_and_syntax_helpers_never_panic(
        text in ".{0,512}",
        tick_count in 1usize..6,
    ) {
        let _ = headings(&text);
        let _ = tasks(&text);
        let mut in_fence = None;
        for line in text.lines() {
            let _ = fence_marker(line);
            let _ = update_fence(&mut in_fence, line);
            let _ = heading_level(line.trim());
            let _ = split_trailing_block_id(line);
        }
        let bytes = text.as_bytes();
        let _ = find_closing_ticks(bytes, 0, bytes.len(), tick_count);
        let _ = map_outside_code(&text, |s| s.to_owned());
    }

    #[test]
    fn media_helpers_never_panic(name in ".{0,128}") {
        let _ = extension(&name);
        let mt = media_type(&name);
        prop_assert!(!mt.is_empty());
    }
}

#[cfg(feature = "html")]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn render_publication_never_panics_and_omits_raw_scripts(
        md in ".{0,512}",
        payload in "[a-zA-Z0-9_]{1,32}",
    ) {
        let _ = refmd_markdown::render_publication(&md);
        let adversarial = format!(
            "{md}\n\n<script>{payload}</script>\n\n[click](javascript:{payload})\n"
        );
        let rendered = refmd_markdown::render_publication(&adversarial);
        let lower = rendered.html.to_ascii_lowercase();
        prop_assert!(!lower.contains("<script"));
        prop_assert!(!lower.contains("href=\"javascript:"));
    }
}
