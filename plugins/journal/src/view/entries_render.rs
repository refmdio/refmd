//! Entry JSON projection and gallery masonry column layout.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::entries::Entry;

use super::filter::{collapse_entry_text, strip_first_markdown_image, task_counts};
use super::meta::Meta;
use super::state::State;

#[allow(clippy::too_many_arguments)]
pub(super) fn build_entry_json(
    entry: &Entry,
    index: usize,
    state: &State,
    meta: &Meta,
    show_authors: bool,
    today_date: &str,
    flat_tag_lookup: &BTreeMap<String, usize>,
    reply_pairs: &mut Vec<(String, String)>,
    date_counts: &BTreeMap<String, usize>,
    show_date_header: bool,
    show_pinned_header: bool,
    language: &str,
) -> Value {
    let author = show_authors
        .then(|| meta.authors.get(&entry.id).cloned())
        .flatten();
    let replies: Vec<Value> = meta
        .replies
        .get(&entry.id)
        .into_iter()
        .flatten()
        .map(|reply| {
            let r_index = reply_pairs.len();
            reply_pairs.push((entry.id.clone(), reply.id.clone()));
            json!({
                "index": r_index,
                "id": reply.id,
                "author": reply.author,
                "when": format!("{} {}", reply.date.replace('-', "/"), reply.time),
                "text": reply.text,
            })
        })
        .collect();
    let reply_count = replies.len();
    let entry_tags = entry.tags();
    let tag_items: Vec<Value> = entry_tags
        .iter()
        .filter_map(|t| {
            flat_tag_lookup.get(t).map(|&tag_idx| {
                json!({
                    "index": tag_idx,
                    "name": t,
                })
            })
        })
        .collect();
    let first_line: String = entry
        .text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    // Right-align own entries even in single-user journals.
    let is_self = !show_authors || author.is_none() || author == state.author;
    let image_md = entry.first_image().map(|url| format!("![]({url})"));
    let gallery_text = if image_md.is_some() {
        strip_first_markdown_image(&entry.text)
    } else {
        entry.text.clone()
    };

    let (is_long, collapsed_text) = collapse_entry_text(&entry.text);
    let expanded = state.expanded_entries.contains(&entry.id);
    let collapsed = is_long && !expanded;
    let display_text = if collapsed {
        collapsed_text
    } else {
        entry.text.clone()
    };

    let (gallery_long, gallery_collapsed_text) = collapse_entry_text(&gallery_text);
    let gallery_collapsed = gallery_long && !expanded;
    let gallery_display_text = if gallery_collapsed {
        gallery_collapsed_text
    } else {
        gallery_text.clone()
    };

    let (tasks_done, tasks_total) = task_counts(&entry.text);
    let task_progress = (tasks_total > 0).then(|| format!("{tasks_done}/{tasks_total}"));
    let date_count = date_counts.get(&entry.date).copied().unwrap_or(1);

    let mut obj = Map::new();
    obj.insert("index".into(), json!(index));
    obj.insert("id".into(), json!(entry.id));
    obj.insert("date".into(), json!(entry.date));
    obj.insert("time".into(), json!(entry.time));
    obj.insert(
        "when".into(),
        json!(format!("{} {}", entry.date.replace('-', "/"), entry.time)),
    );
    obj.insert("show_date_header".into(), json!(show_date_header));
    obj.insert("show_pinned_header".into(), json!(show_pinned_header));
    obj.insert("date_is_today".into(), json!(entry.date == today_date));
    obj.insert("date_count".into(), json!(date_count));
    obj.insert("author".into(), json!(author));
    obj.insert("is_self".into(), json!(is_self));
    obj.insert("text".into(), json!(entry.text));
    obj.insert("display_text".into(), json!(display_text));
    obj.insert("gallery_text".into(), json!(gallery_text));
    obj.insert("gallery_display_text".into(), json!(gallery_display_text));
    obj.insert("is_long".into(), json!(is_long));
    obj.insert("gallery_is_long".into(), json!(gallery_long));
    obj.insert("expanded".into(), json!(expanded));
    obj.insert("collapsed".into(), json!(collapsed));
    obj.insert("snippet".into(), json!(first_line));
    obj.insert("tags".into(), json!(entry_tags));
    obj.insert("tag_items".into(), json!(tag_items));
    obj.insert(
        "tags_joined".into(),
        json!(
            entry_tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    );
    obj.insert("image_md".into(), json!(image_md));
    obj.insert("has_links".into(), json!(entry.has_links()));
    obj.insert("has_code".into(), json!(entry.has_code()));
    obj.insert("task_progress".into(), json!(task_progress));
    obj.insert("pinned".into(), json!(meta.pinned.contains(&entry.id)));
    obj.insert("archived".into(), json!(meta.archived.contains(&entry.id)));
    obj.insert(
        "editing".into(),
        json!(state.editable && state.editing.as_deref() == Some(entry.id.as_str())),
    );
    obj.insert(
        "replying".into(),
        json!(state.editable && state.replying.as_deref() == Some(entry.id.as_str())),
    );
    obj.insert("replies".into(), json!(replies));
    obj.insert("reply_count".into(), json!(reply_count));
    obj.insert(
        "label".into(),
        json!(crate::locale::t_with(
            language,
            "entry-label",
            &[("date", &entry.date), ("time", &entry.time)],
        )),
    );
    Value::Object(obj)
}

/// Distributes entries across `num_cols` Masonry columns balanced by estimated
/// rendered height (text length + lines + cover image weight).
pub(super) fn build_masonry_columns(entries: &[Value], compact: bool) -> Vec<Vec<Value>> {
    if entries.is_empty() {
        return Vec::new();
    }
    let desired = if compact { 2 } else { 3 };
    let num_cols = desired.min(entries.len()).max(1);
    let mut cols: Vec<Vec<Value>> = vec![Vec::new(); num_cols];
    let mut heights: Vec<usize> = vec![0; num_cols];

    for entry in entries {
        let text = entry["gallery_display_text"].as_str().unwrap_or_default();
        let has_image = entry["image_md"].is_string();
        let chars = text.chars().count();
        let lines = text.lines().count().max(1);
        let weight = 64 + chars + lines * 32 + if has_image { 220 } else { 0 };

        let best_col = heights
            .iter()
            .enumerate()
            .min_by_key(|&(_, h)| *h)
            .map_or(0, |(idx, _)| idx);
        cols[best_col].push(entry.clone());
        heights[best_col] += weight;
    }

    cols
}
