//! The journal's view: multi-layout quick-capture timeline (`Stream`,
//! `Moments`, `Gallery`, `Table`, `Calendar`, `Chat`), clickable 5-level
//! activity heatmap, collapsible & pinnable hierarchical tag tree, saved
//! queries, content-type filters, pins, archive, recycle bin (trash), and
//! interactive daily review stage.

mod entries_render;
mod filter;
mod meta;
mod state;
mod widgets;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::clock;
use crate::entries::{self, Entry};

pub use filter::{collapse_entry_text, strip_first_markdown_image, task_counts};
pub use meta::{Meta, Reply, SavedQuery, TrashedEntry};
pub use state::{ComputedIndex, ContentType, Layout, ReviewScope, SortDir, State, Tab, TableSort};

use entries_render::{build_entry_json, build_masonry_columns};
use filter::{review_rank, shown, shown_without_day};
use widgets::{build_tag_tree, calendar, clickable_heatmap};

/// How many weeks the activity heatmap shows.
pub const WEEKS: i64 = 15;
/// How many entries the timeline shows at first in non-virtualized layouts.
pub const PAGE: usize = 40;
/// How many entries the virtualized `<refmd-list>` stream exposes per page.
pub const STREAM_PAGE: usize = 500;

#[cfg(test)]
pub fn data(text: &str, state: &State, today: i64, _theme: &Value, language: &str) -> Value {
    data_with_meta(text, state, &Meta::default(), today, language).0
}

pub fn data_with_meta(
    text: &str,
    state: &State,
    meta: &Meta,
    today: i64,
    language: &str,
) -> (Value, ComputedIndex) {
    let days = entries::parse(text);
    let timeline = entries::timeline(&days);
    let total = timeline.len();
    let today_date = clock::date(today);
    let show_authors = meta.show_authors(state.author.as_deref());

    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    let mut tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut open_tasks_count = 0usize;
    let mut pinned_count = 0usize;
    let mut archived_count = 0usize;
    for entry in &timeline {
        let is_archived = meta.archived.contains(&entry.id);
        if is_archived {
            archived_count += 1;
            continue;
        }
        if meta.pinned.contains(&entry.id) {
            pinned_count += 1;
        }
        if entry.has_open_tasks() {
            open_tasks_count += 1;
        }
        if let Some(day) = clock::days(&entry.date) {
            *counts.entry(day).or_default() += 1;
        }
        for tag in entry.tags() {
            *tags.entry(tag).or_default() += 1;
        }
    }
    let recent: usize = counts
        .range(today - WEEKS * 7..=today)
        .map(|(_, count)| count)
        .sum();
    let mut tag_list: Vec<(String, usize)> = tags.clone().into_iter().collect();
    tag_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let flat_tags: Vec<String> = tag_list.iter().map(|(n, _)| n.clone()).collect();
    let flat_tag_lookup: BTreeMap<String, usize> = flat_tags
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();

    // Entries grouped by date (filtered by tab/ctype/tag/search, NOT day) for
    // the full monthly Calendar view.
    let mut entries_by_date: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    for entry in &timeline {
        if shown_without_day(entry, state, meta, today) {
            entries_by_date
                .entry(entry.date.clone())
                .or_default()
                .push(entry);
        }
    }

    let (month_label, month_prefix, weeks) = calendar(today, state, &entries_by_date, language);

    let mut matching: Vec<&Entry> = timeline
        .iter()
        .copied()
        .filter(|entry| shown(entry, state, meta, today))
        .collect();

    // In Calendar view without an explicit day filter, focus entries below the
    // grid on the displayed month.
    if state.tab != Tab::Review
        && state.tab != Tab::Trash
        && state.layout == Layout::Calendar
        && state.day.is_none()
    {
        matching.retain(|e| e.date.starts_with(&month_prefix));
    }

    let mut reply_pairs: Vec<(String, String)> = Vec::new();
    let mut review_json = Value::Null;
    let mut review_total = 0usize;

    if state.tab == Tab::Review {
        let candidates: Vec<&Entry> = match state.review_scope {
            ReviewScope::Random => {
                let mut list = matching.clone();
                list.sort_by_key(|entry| review_rank(&entry.id, state.review_seed));
                list
            }
            ReviewScope::OnThisDay => {
                let mm_dd = today_date.get(5..).unwrap_or_default();
                matching
                    .iter()
                    .copied()
                    .filter(|e| e.date.get(5..) == Some(mm_dd))
                    .collect()
            }
            ReviewScope::RecentWeek => {
                let mut list: Vec<&Entry> = matching
                    .iter()
                    .copied()
                    .filter(|e| clock::days(&e.date).is_some_and(|d| d >= today - 6 && d <= today))
                    .collect();
                list.sort_by_key(|entry| review_rank(&entry.id, state.review_seed));
                list
            }
        };
        let deck_len = candidates.len();
        review_total = deck_len;
        if deck_len > 0 {
            let idx = state.review_index % deck_len;
            let pos = idx + 1;
            let progress_pct = ((pos * 100) / deck_len).clamp(1, 100);
            let active_entry = candidates[idx];
            let mut single_date_counts = BTreeMap::new();
            single_date_counts.insert(active_entry.date.clone(), 1usize);
            let entry_val = build_entry_json(
                active_entry,
                0,
                state,
                meta,
                show_authors,
                &today_date,
                &flat_tag_lookup,
                &mut reply_pairs,
                &single_date_counts,
                false,
                false,
                language,
            );
            review_json = json!({
                "scope": state.review_scope.as_str(),
                "total": deck_len,
                "pos": pos,
                "progress_pct": progress_pct,
                "has_nav": deck_len > 1,
                "stack_1": deck_len > 1,
                "stack_2": deck_len > 2,
                "entry": entry_val,
            });
            // Keep matching aligned with candidates so `shown` reflects the deck count.
            matching = candidates;
        } else {
            review_json = json!({
                "scope": state.review_scope.as_str(),
                "total": 0,
                "pos": 0,
                "progress_pct": 0,
                "has_nav": false,
                "stack_1": false,
                "stack_2": false,
                "entry": Value::Null,
            });
            matching.clear();
        }
    } else if state.layout == Layout::Table && state.table_sort_dir != SortDir::None {
        matching.sort_by(|a, b| {
            let ord = match state.table_sort {
                TableSort::When => {
                    (a.date.as_str(), a.time.as_str()).cmp(&(b.date.as_str(), b.time.as_str()))
                }
                TableSort::Text => a.text.to_lowercase().cmp(&b.text.to_lowercase()),
                TableSort::Tags => a.tags().join(",").cmp(&b.tags().join(",")),
                TableSort::Replies => {
                    let ra = meta.replies.get(&a.id).map_or(0, Vec::len);
                    let rb = meta.replies.get(&b.id).map_or(0, Vec::len);
                    ra.cmp(&rb)
                }
            };
            if state.table_sort_dir == SortDir::Desc {
                ord.reverse()
            } else {
                ord
            }
        });
    } else {
        // Chat defaults to chronological (oldest-first); toggling `sort_asc` flips it cleanly.
        if state.sort_asc != (state.layout == Layout::Chat) {
            matching.reverse();
        }
        if state.tab != Tab::Archived && state.layout != Layout::Chat {
            matching.sort_by_key(|entry| !meta.pinned.contains(&entry.id));
        }
    }

    let virtual_stream = !state.embedded
        && !state.compact
        && state.tab != Tab::Trash
        && state.tab != Tab::Review
        && state.layout == Layout::Stream;
    let effective_limit = if virtual_stream {
        state.limit.max(STREAM_PAGE)
    } else {
        state.limit
    };
    let page_step = if virtual_stream { STREAM_PAGE } else { PAGE };

    let mut pinned_visible_count = 0usize;
    let entries: Vec<Value> = if state.tab == Tab::Review {
        Vec::new()
    } else {
        let visible_slice: Vec<&Entry> = matching.iter().copied().take(effective_limit).collect();
        let pinned_at_top = state.tab != Tab::Archived && state.layout != Layout::Chat;
        let mut date_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut has_unpinned = false;
        for entry in &visible_slice {
            if pinned_at_top && meta.pinned.contains(&entry.id) {
                pinned_visible_count += 1;
            } else {
                has_unpinned = true;
                *date_counts.entry(entry.date.clone()).or_default() += 1;
            }
        }
        let mut prev_date: Option<&str> = None;
        visible_slice
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let is_pinned_group = pinned_at_top && meta.pinned.contains(&entry.id);
                let show_pinned_header = is_pinned_group && idx == 0 && has_unpinned;
                let show_date_header = if is_pinned_group {
                    false
                } else {
                    let changed = prev_date != Some(entry.date.as_str());
                    prev_date = Some(entry.date.as_str());
                    changed
                };
                build_entry_json(
                    entry,
                    idx,
                    state,
                    meta,
                    show_authors,
                    &today_date,
                    &flat_tag_lookup,
                    &mut reply_pairs,
                    &date_counts,
                    show_date_header,
                    show_pinned_header,
                    language,
                )
            })
            .collect()
    };

    let gallery_cols = if state.layout == Layout::Gallery && state.tab != Tab::Trash {
        build_masonry_columns(&entries, state.compact)
    } else {
        Vec::new()
    };

    let trash_items: Vec<Value> = meta
        .trashed
        .iter()
        .enumerate()
        .rev()
        .map(|(idx, item)| {
            json!({
                "index": idx,
                "id": item.id,
                "when": format!("{} {}", item.date.replace('-', "/"), item.time),
                "text": item.text,
                "deleted_at": item.deleted_at,
                "confirming_purge": state.confirm_purge_trash == Some(idx),
            })
        })
        .collect();

    let queries_json: Vec<Value> = meta
        .queries
        .iter()
        .enumerate()
        .map(|(idx, q)| {
            json!({
                "index": idx,
                "name": q.name,
            })
        })
        .collect();

    let trimmed_search = state.search.trim();
    let filtering = state.tag.is_some()
        || state.day.is_some()
        || !trimmed_search.is_empty()
        || state.content_type != ContentType::Any;
    let mut filter_parts = Vec::new();
    if let Some(tag) = &state.tag {
        filter_parts.push(format!("#{tag}"));
    }
    if let Some(day) = &state.day {
        filter_parts.push(day.clone());
    }
    if state.content_type != ContentType::Any {
        filter_parts.push(crate::locale::t(language, state.content_type.locale_key()));
    }
    if !trimmed_search.is_empty() {
        filter_parts.push(trimmed_search.to_owned());
    }
    let filter = filter_parts.join(" · ");

    let more = if state.tab == Tab::Review {
        0
    } else {
        matching
            .len()
            .saturating_sub(effective_limit)
            .min(page_step)
    };
    let weekdays_raw = crate::locale::t(language, "weekdays");
    let weekdays: Vec<String> = weekdays_raw.split(',').map(str::to_owned).collect();

    let tags_json: Vec<Value> = tag_list
        .iter()
        .enumerate()
        .map(|(index, (name, count))| {
            json!({
                "index": index,
                "name": name,
                "count": count,
                "selected": state.tag.as_deref() == Some(name.as_str()),
            })
        })
        .collect();
    let quick_tags: Vec<Value> = tags_json.iter().take(3).cloned().collect();
    let (tag_tree, tree_tags, pinned_tag_items, pinned_tag_names) = build_tag_tree(
        &tags,
        state.tag.as_deref(),
        &state.collapsed_tags,
        &meta.pinned_tags,
    );

    let (heatmap, heatmap_months) =
        clickable_heatmap(&counts, today, state.day.as_deref(), language);

    let empty_key = if total == 0 {
        if state.editable {
            "empty"
        } else {
            "empty-readonly"
        }
    } else {
        "no-matches"
    };

    let context_title = if state.tab == Tab::All
        && let Some(tag) = &state.tag
    {
        format!("#{tag}")
    } else {
        crate::locale::t(language, state.tab.locale_key())
    };
    let context_count = if state.tab == Tab::Trash {
        meta.trashed.len()
    } else {
        matching.len()
    };
    let show_composer = state.editable
        && !state.embedded
        && !matches!(state.tab, Tab::Trash | Tab::Archived | Tab::Review);
    let wide_layout = matches!(
        state.layout,
        Layout::Gallery | Layout::Table | Layout::Calendar
    ) && !matches!(state.tab, Tab::Trash | Tab::Review);
    let calendar_section_title = state.day.clone().unwrap_or_else(|| month_label.clone());

    let mut map = Map::new();
    map.insert("draft".into(), json!(state.draft));
    map.insert("search".into(), json!(state.search));
    map.insert("layout".into(), json!(state.layout.as_str()));
    map.insert("tab".into(), json!(state.tab.as_str()));
    map.insert("context_title".into(), json!(context_title));
    map.insert("context_count".into(), json!(context_count));
    map.insert("show_composer".into(), json!(show_composer));
    map.insert("wide_layout".into(), json!(wide_layout));
    map.insert("drawer_open".into(), json!(state.drawer_open));
    map.insert(
        "search_open".into(),
        json!(state.search_open || !trimmed_search.is_empty()),
    );
    map.insert("content_type".into(), json!(state.content_type.as_str()));
    map.insert(
        "content_type_label".into(),
        json!(crate::locale::t(language, state.content_type.locale_key())),
    );
    map.insert(
        "content_type_active".into(),
        json!(state.content_type != ContentType::Any),
    );
    map.insert("active_tag".into(), json!(state.tag));
    map.insert("active_day".into(), json!(state.day));
    map.insert(
        "active_search".into(),
        json!((!trimmed_search.is_empty()).then_some(trimmed_search)),
    );
    map.insert("sort_asc".into(), json!(state.sort_asc));
    map.insert("compact".into(), json!(state.compact));
    map.insert("embedded".into(), json!(state.embedded));
    map.insert(
        "tsort_when".into(),
        json!(if state.table_sort == TableSort::When {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_text".into(),
        json!(if state.table_sort == TableSort::Text {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_tags".into(),
        json!(if state.table_sort == TableSort::Tags {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_replies".into(),
        json!(if state.table_sort == TableSort::Replies {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert("show_save_query".into(), json!(state.show_save_query));
    map.insert("query_name_draft".into(), json!(state.query_name_draft));
    map.insert(
        "confirm_empty_trash".into(),
        json!(state.confirm_empty_trash),
    );
    map.insert("queries".into(), json!(queries_json));
    map.insert("open_tasks_count".into(), json!(open_tasks_count));
    map.insert("pinned_count".into(), json!(pinned_count));
    map.insert("archived_count".into(), json!(archived_count));
    map.insert("trash_count".into(), json!(meta.trashed.len()));
    map.insert("trash_items".into(), json!(trash_items));
    map.insert("edit_text".into(), json!(state.edit_text));
    map.insert("edit_time".into(), json!(state.edit_time));
    map.insert("reply_text".into(), json!(state.reply_text));
    map.insert("editable".into(), json!(state.editable));
    map.insert(
        "message".into(),
        json!(
            state
                .message
                .map(|(key, failed)| json!({ "key": key, "failed": failed }))
        ),
    );
    map.insert("entries".into(), json!(entries));
    map.insert("gallery_cols".into(), json!(gallery_cols));
    map.insert("review".into(), review_json);
    map.insert("total".into(), json!(total));
    map.insert("shown".into(), json!(matching.len()));
    map.insert("filtering".into(), json!(filtering));
    map.insert("filter".into(), json!(filter));
    map.insert("more".into(), json!(more));
    map.insert("empty".into(), json!(empty_key));
    map.insert(
        "stats".into(),
        json!({
            "entries": total.saturating_sub(archived_count),
            "tags": tags.len(),
            "days": counts.len(),
            "today": counts.get(&today).copied().unwrap_or(0),
        }),
    );
    map.insert("pinned_visible_count".into(), json!(pinned_visible_count));
    map.insert("heatmap".into(), json!(heatmap));
    map.insert("heatmap_months".into(), json!(heatmap_months));
    map.insert("heatmap_recent".into(), json!(recent));
    map.insert(
        "heatmap_summary".into(),
        json!(crate::locale::t_with(
            language,
            "heatmap-summary",
            &[
                ("weeks", &WEEKS.to_string()),
                ("recent", &recent.to_string()),
            ],
        )),
    );
    map.insert(
        "activity_label".into(),
        json!(crate::locale::t_with(
            language,
            "activity-label",
            &[
                ("weeks", &WEEKS.to_string()),
                ("recent", &recent.to_string()),
            ],
        )),
    );
    map.insert("tags".into(), json!(tags_json));
    map.insert("quick_tags".into(), json!(quick_tags));
    map.insert("pinned_tags".into(), json!(pinned_tag_items));
    map.insert("tag_tree".into(), json!(tag_tree));
    map.insert("month".into(), json!(month_label));
    map.insert(
        "calendar_section_title".into(),
        json!(calendar_section_title),
    );
    map.insert("weekdays".into(), json!(weekdays));
    map.insert("weeks".into(), json!(weeks));

    (
        Value::Object(map),
        ComputedIndex {
            flat_tags,
            tree_tags,
            pinned_tags: pinned_tag_names,
            reply_pairs,
            journals: Vec::new(),
            review_total,
        },
    )
}
