//! Shared parser and path-sanitization fuzz oracles for `refmd-engine`,
//! exercised by both property tests and `test/fuzz` targets.

use std::collections::BTreeSet;

use crate::transfer::{self, markdown};

/// Exercises attachment filename sanitization and asserts path-safety invariants.
pub fn fuzz_attachment_name(name: &str) {
    let safe = crate::document::sanitize_attachment_name(name);
    assert!(!safe.is_empty());
    assert!(!safe.contains('/'));
    assert!(!safe.contains('\\'));
    assert!(!safe.starts_with('.'));
}

/// Exercises Markdown link rewriting, front-matter splitting, tag/alias extraction,
/// and percent-encoding helpers on arbitrary UTF-8 input.
pub fn fuzz_transfer_markdown(text: &str) {
    let _ = markdown::rewrite_links(text, |_| None);
    let _ = markdown::rewrite_links(text, |link| match link {
        markdown::Link::Wiki { target, .. } => Some(format!("refmd://wiki/{target}")),
        markdown::Link::Markdown { url, .. } => Some(format!("refmd://md/{url}")),
    });
    let (front, body) = markdown::split_front_matter(text);
    if let Some(front) = front {
        let _ = markdown::take_front_matter_tags(front);
        let _ = markdown::front_matter_aliases(front);
    }
    let _ = markdown::take_front_matter_tags(text);
    let _ = markdown::front_matter_aliases(text);
    let _ = markdown::normalize_tag(text);
    let _ = markdown::inline_tags(body);
    let decoded = markdown::percent_decode(text);
    let _ = markdown::percent_encode_path(&decoded);
}

/// Exercises transfer filename sanitization, collision deduplication, extension
/// classification, and `refmd://items/...` URI parsing.
pub fn fuzz_transfer_filenames(text: &str) {
    let name = transfer::file_name(text);
    let mut used = BTreeSet::new();
    let _ = transfer::unique(name.clone(), &mut used);
    let _ = transfer::unique(name, &mut used);
    let _ = transfer::unique_file(text.to_owned(), "md", &mut used);
    let _ = transfer::is_markdown(text);
    let _ = transfer::is_zip(text);
    let _ = transfer::is_hidden(text);
    let _ = transfer::item_reference(text);
}
