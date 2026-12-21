//! Activity heatmap, hierarchical tag tree, and monthly calendar builders.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::clock;
use crate::entries::Entry;

use super::WEEKS;
use super::state::State;

/// Builds clickable heatmap columns (15 weeks x 7 days) using a 5-level green
/// scale (`lv-0`..`lv-4`), plus aligned month labels along the top.
pub(super) fn clickable_heatmap(
    counts: &BTreeMap<i64, usize>,
    today: i64,
    selected_day: Option<&str>,
    language: &str,
) -> (Vec<Vec<Value>>, Vec<String>) {
    let first = today - clock::weekday(today) as i64 - (WEEKS - 1) * 7;
    let mut cols = Vec::with_capacity(WEEKS as usize);
    let mut col_months = Vec::with_capacity(WEEKS as usize);
    for week in 0..WEEKS {
        let week_start = first + week * 7;
        let start_date = clock::date(week_start);
        let start_month: i64 = start_date[5..7].parse().unwrap_or(1);
        col_months.push(start_month);

        let mut col = Vec::with_capacity(7);
        for dow in 0..7 {
            let day = week_start + dow;
            let future = day > today;
            let date = clock::date(day);
            let count = if future {
                0
            } else {
                counts.get(&day).copied().unwrap_or(0)
            };
            let level = match count {
                0 => 0,
                1 => 1,
                2 => 2,
                3 | 4 => 3,
                _ => 4,
            };
            let label =
                crate::locale::t_count_with(language, "day-label", count, &[("date", &date)]);
            col.push(json!({
                "date": date,
                "count": count,
                "level": level,
                "today": day == today,
                "future": future,
                "selected": selected_day == Some(date.as_str()),
                "label": label,
            }));
        }
        cols.push(col);
    }

    let mut month_labels = Vec::with_capacity(WEEKS as usize);
    let mut prev_month = 0i64;
    for (idx, &m) in col_months.iter().enumerate() {
        let next_changes = idx == 0 && col_months.get(1).is_some_and(|&next_m| next_m != m);
        if (idx == 0 && !next_changes) || (idx > 0 && m != prev_month) {
            month_labels.push(crate::locale::t(language, &format!("month-short-{m}")));
        } else {
            month_labels.push(String::new());
        }
        prev_month = m;
    }

    (cols, month_labels)
}

/// Builds a hierarchical, collapsible, pinnable tag tree with safe numeric
/// indices for DOM IDs.
pub(super) fn build_tag_tree(
    tags: &BTreeMap<String, usize>,
    selected: Option<&str>,
    collapsed_tags: &BTreeSet<String>,
    pinned_tags: &BTreeSet<String>,
) -> (Vec<Value>, Vec<String>, Vec<Value>, Vec<String>) {
    let mut hierarchy: BTreeMap<String, usize> = BTreeMap::new();
    for (tag, count) in tags {
        let mut prefix = String::new();
        for (i, part) in tag.split('/').enumerate() {
            if i > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            *hierarchy.entry(prefix.clone()).or_default() += count;
        }
    }

    let all_keys: Vec<String> = hierarchy.keys().cloned().collect();
    let mut tree_names = Vec::with_capacity(hierarchy.len());
    let mut tree_items = Vec::new();

    for (full, count) in &hierarchy {
        // Hide descendants if any strict ancestor folder is collapsed.
        let mut ancestor_collapsed = false;
        let mut cursor = full.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if collapsed_tags.contains(parent) {
                ancestor_collapsed = true;
                break;
            }
            cursor = parent;
        }
        if ancestor_collapsed {
            continue;
        }

        let child_prefix = format!("{full}/");
        let has_children = all_keys.iter().any(|k| k.starts_with(&child_prefix));
        let depth = full.matches('/').count();
        let depth_clamped = depth.min(3);
        let short = full.rsplit('/').next().unwrap_or(full).to_owned();
        let sel = selected == Some(full.as_str());
        let is_collapsed = has_children && collapsed_tags.contains(full);
        let is_pinned = pinned_tags.contains(full);
        let index = tree_names.len();
        tree_names.push(full.clone());

        tree_items.push(json!({
            "index": index,
            "name": full,
            "short": short,
            "depth": depth,
            "depth_clamped": depth_clamped,
            "nested": depth > 0,
            "has_children": has_children,
            "collapsed": is_collapsed,
            "pinned": is_pinned,
            "count": count,
            "selected": sel,
        }));
    }

    let mut pinned_names = Vec::new();
    let mut pinned_items = Vec::new();
    for full in pinned_tags {
        let count = hierarchy.get(full).copied().unwrap_or(0);
        let short = full.rsplit('/').next().unwrap_or(full).to_owned();
        let index = pinned_names.len();
        pinned_names.push(full.clone());
        pinned_items.push(json!({
            "index": index,
            "name": full,
            "short": short,
            "count": count,
            "selected": selected == Some(full.as_str()),
        }));
    }

    (tree_items, tree_names, pinned_items, pinned_names)
}

fn month_of(today: i64, offset: i64) -> (i64, i64) {
    let date = clock::date(today);
    let year: i64 = date[..4].parse().unwrap_or(1970);
    let month: i64 = date[5..7].parse().unwrap_or(1);
    let index = year * 12 + (month - 1) + offset;
    (index.div_euclid(12), index.rem_euclid(12) + 1)
}

fn short_snippet(text: &str, max_chars: usize) -> String {
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    let count = first.chars().count();
    if count <= max_chars {
        first.to_owned()
    } else {
        let mut s: String = first.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

pub(super) fn calendar(
    today: i64,
    state: &State,
    entries_by_date: &BTreeMap<String, Vec<&Entry>>,
    language: &str,
) -> (String, String, Vec<Vec<Value>>) {
    let (year, month) = month_of(today, state.month);
    let month_prefix = format!("{year:04}-{month:02}");
    let first = clock::days(&format!("{year:04}-{month:02}-01")).unwrap_or(today);
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next = clock::days(&format!("{next_year:04}-{next_month:02}-01")).unwrap_or(first + 31);
    let start = first - clock::weekday(first) as i64;
    let mut weeks = Vec::new();
    let mut day = start;
    while day < next {
        let mut week = Vec::new();
        for _ in 0..7 {
            let date = clock::date(day);
            let day_entries = entries_by_date.get(&date).map(Vec::as_slice).unwrap_or(&[]);
            let count = day_entries.len();
            let previews: Vec<String> = day_entries
                .iter()
                .take(2)
                .map(|e| short_snippet(&e.text, 26))
                .collect();
            let overflow = count.saturating_sub(2);
            week.push(json!({
                "date": date,
                "day": date[8..].trim_start_matches('0'),
                "in_month": (first..next).contains(&day),
                "count": count,
                "previews": previews,
                "overflow": overflow,
                "today": day == today,
                "selected": state.day.as_deref() == Some(date.as_str()),
                "label": crate::locale::t_count_with(
                    language,
                    "day-label",
                    count,
                    &[("date", &date)],
                ),
            }));
            day += 1;
        }
        weeks.push(week);
    }
    let month_name = crate::locale::t(language, &format!("month-{month}"));
    let label = crate::locale::t_with(
        language,
        "month-format",
        &[
            ("year", &year.to_string()),
            ("month", &month.to_string()),
            ("month_name", &month_name),
        ],
    );
    (label, month_prefix, weeks)
}
