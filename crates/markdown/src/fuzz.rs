//! Single-source fuzz harnesses and invariant oracles for `refmd-markdown`.

use std::collections::BTreeMap;

use crate::front_matter::{
    PropertyType, PropertyValue, add, apply_edit, coerce, emit_key, emit_str, end, mask, of, parse,
    parse_model, remove, rename, retype_value, set_value, split,
};
use crate::media::{extension, media_type};
use crate::outline::{headings, tasks};
use crate::references::{
    block_ids, embeds, inline_tag_spans, inline_tags, parse_embed_line, parse_image_line,
    parse_size_spec, parse_wiki_target, split_alt_size, tag_at,
};
use crate::syntax::{
    fence_marker, find_closing_ticks, heading_level, map_outside_code, split_trailing_block_id,
    update_fence,
};

/// Fuzzes YAML front matter splitting, masking, and parsing invariants.
pub fn fuzz_front_matter(doc: &str) {
    let (front, body) = split(doc);
    let _ = end(doc);
    let masked = mask(doc);
    assert_eq!(
        masked.len(),
        doc.len(),
        "front_matter::mask must preserve byte length"
    );
    let _ = of(doc);
    if let Some(fm) = front {
        let _ = parse(fm);
    }
    let _ = parse(doc);
    let _ = parse(body);
    let _ = parse_model(doc, &BTreeMap::new());
}

/// Fuzzes front matter property editing helpers (`set_value`, `rename`,
/// `remove`, `add`, `apply_edit`, `coerce`, `retype_value`).
pub fn fuzz_front_matter_edits(
    doc: &str,
    key: &str,
    new_key: &str,
    raw_val: &str,
    prop_type: PropertyType,
    target_type: PropertyType,
) {
    let _ = emit_key(key);
    let _ = emit_str(raw_val);
    let value = coerce(prop_type, raw_val).unwrap_or_else(|| PropertyValue::Text(raw_val.into()));
    let _ = retype_value(&value, target_type);

    let overrides = BTreeMap::new();
    if let Some(te) = set_value(doc, key, prop_type, &value, &overrides) {
        let _ = apply_edit(doc, &te);
    }
    if let Some(te) = rename(doc, key, new_key) {
        let _ = apply_edit(doc, &te);
    }
    if let Some(te) = remove(doc, key) {
        let _ = apply_edit(doc, &te);
    }
    if let Some(te) = add(doc, key, prop_type, &value) {
        let _ = apply_edit(doc, &te);
    }
}

/// Fuzzes wiki links, embeds, images, size specs, inline tags, and block IDs.
pub fn fuzz_references(text: &str, offset: usize) {
    let _ = parse_wiki_target(text);
    let _ = parse_embed_line(text);
    let _ = parse_image_line(text);
    let _ = split_alt_size(text);
    let _ = parse_size_spec(text);
    let spans = inline_tag_spans(text);
    for (range, _) in &spans {
        assert!(range.start <= range.end && range.end <= text.len());
        assert!(text.is_char_boundary(range.start));
        assert!(text.is_char_boundary(range.end));
    }
    let _ = inline_tags(text);
    let _ = tag_at(text, offset.min(text.len()));
    let _ = embeds(text);
    let _ = block_ids(text);
}

/// Fuzzes heading/task outline extraction, code-fence syntax helpers, and
/// media MIME classification.
pub fn fuzz_outline_and_syntax(text: &str, tick_count: usize) {
    let _ = headings(text);
    let _ = tasks(text);
    let mut in_fence = None;
    for line in text.lines() {
        let _ = fence_marker(line);
        let _ = update_fence(&mut in_fence, line);
        let _ = heading_level(line.trim());
        let _ = split_trailing_block_id(line);
    }
    let bytes = text.as_bytes();
    let _ = find_closing_ticks(bytes, 0, bytes.len(), tick_count.max(1));
    let _ = map_outside_code(text, ToOwned::to_owned);
    fuzz_media(text);
}

/// Fuzzes media extension and MIME type classification.
pub fn fuzz_media(name: &str) {
    let _ = extension(name);
    let mt = media_type(name);
    assert!(!mt.is_empty(), "media_type must never be empty");
}

/// Fuzzes full HTML publication rendering and enforces XSS/unsafe-link
/// security invariants (no raw `<script`, no `href="javascript:` or
/// `href="vbscript:` bypasses).
#[cfg(feature = "html")]
pub fn fuzz_render_publication(markdown: &str) {
    let rendered = crate::render_publication(markdown);
    let lower = rendered.html.to_ascii_lowercase();
    assert!(
        !lower.contains("<script"),
        "rendered publication HTML contained raw <script tag"
    );
    assert!(
        !lower.contains("href=\"javascript:"),
        "rendered publication HTML contained javascript: href"
    );
    assert!(
        !lower.contains("href=\"vbscript:"),
        "rendered publication HTML contained vbscript: href"
    );
}
