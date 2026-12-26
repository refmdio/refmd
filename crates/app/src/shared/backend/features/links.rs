//! Outgoing links, unlinked mention detection, and note extraction helpers.

use std::collections::HashSet;

use crate::shared::model::{DocumentItem, ItemId};

/// Collects unique outgoing target IDs (`refmd://items/{workspace}/{item}`) in
/// `text`, excluding `current`, in order of first appearance.
fn linked_target_ids(text: &str, workspace: ItemId, current: ItemId) -> Vec<ItemId> {
    if text.is_empty() {
        return Vec::new();
    }
    let prefix = format!("refmd://items/{}/", workspace.encode());
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&prefix) {
        let after = &rest[pos + prefix.len()..];
        let id_len = after
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(after.len());
        let encoded = &after[..id_len];
        if let Some(target) = ItemId::decode(encoded)
            && target != current
            && seen.insert(target)
        {
            ids.push(target);
        }
        rest = &after[id_len..];
    }
    ids
}

/// Finds outgoing links (`refmd://items/{workspace}/{item}`) in `text` that
/// target documents in `documents`.
pub fn outgoing_links(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    let ids = linked_target_ids(text, workspace, current);
    if ids.is_empty() || documents.is_empty() {
        return Vec::new();
    }
    ids.into_iter()
        .filter_map(|target| {
            documents
                .iter()
                .find(|d| d.resource == target && !d.is_folder())
                .cloned()
        })
        .collect()
}

/// Finds documents in `documents` whose title appears in `text` outside of
/// already-linked occurrences, excluding `current` and already-linked targets.
pub fn unlinked_mentions(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    if text.is_empty() || documents.is_empty() {
        return Vec::new();
    }
    let linked: HashSet<ItemId> = linked_target_ids(text, workspace, current)
        .into_iter()
        .collect();
    let mut mentions = Vec::new();
    for doc in documents {
        if doc.resource == current || doc.is_folder() || linked.contains(&doc.resource) {
            continue;
        }
        let title = doc.title.trim();
        if title.chars().count() < 2 {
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

#[cfg(test)]
mod tests {
    use refmd_model::{KIND_FOLDER, KIND_MARKDOWN};

    use super::{DocumentItem, ItemId, outgoing_links, unlinked_mentions};

    fn doc(id: u8, title: &str, kind: &str) -> DocumentItem {
        DocumentItem {
            resource: ItemId([id; 16]),
            title: title.to_owned(),
            kind: kind.to_owned(),
            parent: None,
            trashed: None,
        }
    }

    #[test]
    fn outgoing_and_unlinked_mentions_skip_linked_current_and_folders() {
        let ws = ItemId([9; 16]);
        let current = doc(1, "Alpha Note", KIND_MARKDOWN);
        let linked = doc(2, "Beta Spec", KIND_MARKDOWN);
        let unlinked = doc(3, "Gamma Plan", KIND_MARKDOWN);
        let folder = doc(4, "Delta Folder", KIND_FOLDER);
        let docs = vec![
            current.clone(),
            linked.clone(),
            unlinked.clone(),
            folder.clone(),
        ];

        let text = format!(
            "See [Beta Spec](refmd://items/{}/{}) and Gamma Plan inside Delta Folder or Alpha Note.",
            ws.encode(),
            linked.resource.encode()
        );

        let out = outgoing_links(&text, ws, current.resource, &docs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].resource, linked.resource);

        let mentions = unlinked_mentions(&text, ws, current.resource, &docs);
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].resource, unlinked.resource);
    }
}
