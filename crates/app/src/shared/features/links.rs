//! Outgoing links, unlinked mention detection, and note extraction helpers.

use crate::shared::model::{DocumentItem, ItemId};

/// Finds outgoing links (`refmd://items/{workspace}/{item}`) in `text` that
/// target documents in `documents`.
pub fn outgoing_links(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    let prefix = format!("refmd://items/{}/", workspace.encode());
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&prefix) {
        let after = &rest[pos + prefix.len()..];
        let id_len = after
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(after.len());
        let encoded = &after[..id_len];
        if let Some(target) = ItemId::decode(encoded)
            && target != current
            && !found.iter().any(|d: &DocumentItem| d.resource == target)
            && let Some(doc) = documents
                .iter()
                .find(|d| d.resource == target && !d.is_folder())
        {
            found.push(doc.clone());
        }
        rest = &after[id_len..];
    }
    found
}

/// Finds documents in `documents` whose title appears in `text` outside of
/// already-linked occurrences, excluding `current` and already-linked targets.
pub fn unlinked_mentions(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    let linked = outgoing_links(text, workspace, current, documents);
    let mut mentions = Vec::new();
    for doc in documents {
        if doc.resource == current || doc.is_folder() {
            continue;
        }
        let title = doc.title.trim();
        if title.chars().count() < 2 {
            continue;
        }
        if linked.iter().any(|d| d.resource == doc.resource) {
            continue;
        }
        if find_unlinked_mention(text, title).is_some() {
            mentions.push(doc.clone());
        }
    }
    mentions
}

/// Finds the byte range of the first occurrence of `title` in `text` that is
/// not inside a Markdown link `[...](...)`.
pub fn find_unlinked_mention(text: &str, title: &str) -> Option<std::ops::Range<usize>> {
    if title.is_empty() {
        return None;
    }
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(title) {
        let start = offset + rel;
        let end = start + title.len();
        if !inside_markdown_link(text, start, end) {
            return Some(start..end);
        }
        offset = end;
    }
    None
}

/// Replaces the first unlinked occurrence of `title` in `text` with `link`.
pub fn link_first_mention(text: &str, title: &str, link: &str) -> Option<String> {
    let range = find_unlinked_mention(text, title)?;
    let mut out = String::with_capacity(text.len() + link.len());
    out.push_str(&text[..range.start]);
    out.push_str(link);
    out.push_str(&text[range.end..]);
    Some(out)
}

fn inside_markdown_link(text: &str, start: usize, end: usize) -> bool {
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[end..].find('\n').map_or(text.len(), |i| end + i);
    let before = &text[line_start..start];
    let after = &text[end..line_end];
    // Inside `[...](...)` label or URL.
    let in_brackets = before
        .rfind('[')
        .is_some_and(|open| before[open..].find(']').is_none() && after.contains("]("));
    let in_url = before
        .rfind("](")
        .is_some_and(|open| before[open..].find(')').is_none() && after.contains(')'));
    in_brackets || in_url
}


/// Derives a default title for an extracted note from its first non-empty line.
pub fn default_extract_title(selection: &str) -> String {
    selection
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim())
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(60).collect())
        .unwrap_or_else(|| "Extracted note".to_owned())
}

