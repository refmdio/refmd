//! The journal's view (docs/plugins.md, section 5.8): a box to write an
//! entry in, the activity of the last weeks, filters by tag and text, and
//! the entries newest first, grouped by day, each editable and deletable.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::clock;
use crate::entries::{self, Entry};

/// How many weeks the activity shows.
pub const WEEKS: i64 = 15;
/// How many entries the timeline shows at first, and more at a time.
pub const PAGE: usize = 200;

/// What the reader has done in the view of one journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub draft: String,
    pub search: String,
    /// The tag shown, or all with none.
    pub tag: Option<String>,
    /// The entry being edited, and its text as typed.
    pub editing: Option<String>,
    pub edit_text: String,
    /// How many entries the timeline shows.
    pub limit: usize,
    /// What the last action said, and whether it failed.
    pub message: Option<(Value, bool)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            draft: String::new(),
            search: String::new(),
            tag: None,
            editing: None,
            edit_text: String::new(),
            limit: PAGE,
            message: None,
        }
    }
}

/// A text in the interface's languages.
pub fn t(en: impl Into<String>, ja: impl Into<String>) -> Value {
    json!({ "en": en.into(), "ja": ja.into() })
}

const WEEKDAYS_EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_JA: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];

/// How a day is named over its entries: Today, Yesterday, or its date and
/// day of the week.
fn day_label(date: &str, today: i64) -> Value {
    match clock::days(date) {
        Some(day) if day == today => t("Today", "今日"),
        Some(day) if day == today - 1 => t("Yesterday", "昨日"),
        Some(day) => {
            let weekday = clock::weekday(day);
            t(
                format!("{date} {}", WEEKDAYS_EN[weekday]),
                format!("{date}（{}）", WEEKDAYS_JA[weekday]),
            )
        }
        None => Value::String(date.to_owned()),
    }
}

/// Whether an entry is shown with the filters.
fn shown(entry: &Entry, state: &State) -> bool {
    let tag = state
        .tag
        .as_ref()
        .is_none_or(|tag| entry.tags().iter().any(|own| own == tag));
    let search = state.search.trim().to_lowercase();
    tag && (search.is_empty() || entry.text.to_lowercase().contains(&search))
}

fn color<'a>(theme: &'a Value, name: &str, fallback: &'a str) -> &'a str {
    theme["colors"][name]
        .as_str()
        .filter(|color| color.starts_with('#') && color.len() <= 9)
        .unwrap_or(fallback)
}

/// The activity of the last weeks as an image: a square for each day, the
/// fuller the more entries it has, the weeks from left to right ending with
/// this one.
pub fn activity(counts: &BTreeMap<i64, usize>, today: i64, theme: &Value) -> String {
    const CELL: i64 = 10;
    const STEP: i64 = 12;
    let accent = color(theme, "accent", "#5e81ac");
    let empty = color(theme, "border", "#d0d4da");
    let first = today - clock::weekday(today) as i64 - (WEEKS - 1) * 7;
    let (width, height) = (WEEKS * STEP - (STEP - CELL), 7 * STEP - (STEP - CELL));
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#
    );
    for day in first..=today {
        let (column, row) = ((day - first) / 7, (day - first) % 7);
        let count = counts.get(&day).copied().unwrap_or(0);
        let (fill, opacity) = match count {
            0 => (empty, 1.0),
            1 => (accent, 0.4),
            2 | 3 => (accent, 0.7),
            _ => (accent, 1.0),
        };
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{CELL}" height="{CELL}" rx="2" fill="{fill}" fill-opacity="{opacity}"/>"#,
            column * STEP,
            row * STEP
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// The view of a journal whose text is `text`, on the local day `today`.
pub fn render(text: &str, state: &State, today: i64, theme: &Value) -> Value {
    let days = entries::parse(text);
    let timeline = entries::timeline(&days);
    let total = timeline.len();

    // The entries per day, for the activity and the summary.
    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    for entry in &timeline {
        if let Some(day) = clock::days(&entry.date) {
            *counts.entry(day).or_default() += 1;
        }
    }
    let recent: usize = counts
        .range(today - WEEKS * 7..=today)
        .map(|(_, count)| count)
        .sum();

    let mut children = vec![composer(state)];
    if total > 0 {
        children.push(json!({
            "type": "column",
            "spacing": "small",
            "children": [
                {
                    "type": "image",
                    "name": "journal-activity",
                    "svg": activity(&counts, today, theme),
                    "label": t(
                        format!("Entries in the last {WEEKS} weeks: {recent}"),
                        format!("直近 {WEEKS} 週間のメモ：{recent} 件"),
                    ),
                },
                {
                    "type": "text",
                    "emphasis": "muted",
                    "text": t(
                        format!(
                            "{total} {} on {} {}",
                            if total == 1 { "entry" } else { "entries" },
                            counts.len(),
                            if counts.len() == 1 { "day" } else { "days" },
                        ),
                        format!("{} 日で {total} 件", counts.len()),
                    ),
                },
            ],
        }));
        children.push(filters(&timeline, state));
    }

    let matching: Vec<&Entry> = timeline
        .iter()
        .copied()
        .filter(|entry| shown(entry, state))
        .collect();
    let filtered = state.tag.is_some() || !state.search.trim().is_empty();
    if filtered {
        children.push(json!({
            "type": "text",
            "emphasis": "muted",
            "text": t(
                format!("{} of {total} entries", matching.len()),
                format!("{total} 件中 {} 件", matching.len()),
            ),
        }));
    }
    if total == 0 {
        children.push(json!({
            "type": "text",
            "emphasis": "muted",
            "text": t(
                "No entries yet. Write the first one above.",
                "まだメモはありません。上の欄に書き留めてみましょう。",
            ),
        }));
    }

    // The entries, by day.
    let mut current: Option<&str> = None;
    for entry in matching.iter().take(state.limit) {
        if current != Some(entry.date.as_str()) {
            current = Some(entry.date.as_str());
            children.push(json!({
                "type": "text",
                "emphasis": "strong",
                "name": "journal-day",
                "text": day_label(&entry.date, today),
            }));
        }
        children.push(entry_card(entry, state));
    }
    if matching.len() > state.limit {
        children.push(json!({
            "type": "row",
            "children": [{
                "type": "button",
                "id": "more",
                "label": t(
                    format!("Show {} more", (matching.len() - state.limit).min(PAGE)),
                    format!("さらに {} 件表示", (matching.len() - state.limit).min(PAGE)),
                ),
            }],
        }));
    }
    json!({ "type": "column", "spacing": "large", "children": children })
}

/// The box a new entry is written in.
fn composer(state: &State) -> Value {
    let mut actions = vec![json!({
        "type": "button",
        "id": "add",
        "label": t("Add entry", "書き留める"),
        "primary": true,
    })];
    if let Some((message, failed)) = &state.message {
        actions.push(json!({
            "type": "text",
            "emphasis": if *failed { "error" } else { "muted" },
            "text": message,
        }));
    }
    json!({
        "type": "column",
        "spacing": "small",
        "name": "journal-composer",
        "children": [
            {
                "type": "input",
                "id": "draft",
                "label": t("New entry", "新しいメモ"),
                "value": state.draft,
                "placeholder": t(
                    "What's on your mind? #tags work too",
                    "いま考えていること。#タグ も使えます",
                ),
                "multiline": true,
            },
            { "type": "row", "children": actions },
        ],
    })
}

/// The tag and the text the entries are filtered by.
fn filters(timeline: &[&Entry], state: &State) -> Value {
    let mut tags: BTreeMap<String, usize> = BTreeMap::new();
    for entry in timeline {
        for tag in entry.tags() {
            *tags.entry(tag).or_default() += 1;
        }
    }
    let mut options = vec![json!({ "value": "", "label": t("All tags", "すべてのタグ") })];
    options.extend(
        tags.iter()
            .map(|(tag, count)| json!({ "value": tag, "label": format!("#{tag} ({count})") })),
    );
    let mut children = vec![
        json!({
            "type": "input",
            "id": "search",
            "label": t("Search entries", "メモを検索"),
            "value": state.search,
            "placeholder": t("Words in the entries", "メモに含まれる言葉"),
        }),
        json!({
            "type": "select",
            "id": "tag",
            "label": t("Tag", "タグ"),
            "value": state.tag.clone().unwrap_or_default(),
            "options": options,
        }),
    ];
    if state.tag.is_some() || !state.search.trim().is_empty() {
        children.push(json!({
            "type": "button",
            "id": "clear",
            "label": t("Clear filters", "絞り込みを解除"),
        }));
    }
    json!({ "type": "column", "spacing": "small", "name": "journal-filters", "children": children })
}

/// An entry: when it was written, its text as Markdown, and its actions;
/// or, while it is edited, a box with its text.
fn entry_card(entry: &Entry, state: &State) -> Value {
    if state.editing.as_deref() == Some(entry.id.as_str()) {
        return json!({
            "type": "column",
            "variant": "card",
            "name": "journal-entry",
            "spacing": "small",
            "children": [
                { "type": "text", "emphasis": "muted", "text": entry.time },
                {
                    "type": "input",
                    "id": "edit-text",
                    "label": t(
                        format!("Entry of {} {}", entry.date, entry.time),
                        format!("{} {} のメモ", entry.date, entry.time),
                    ),
                    "value": state.edit_text,
                    "multiline": true,
                },
                {
                    "type": "row",
                    "children": [
                        { "type": "button", "id": "save-edit", "label": t("Save", "保存"), "primary": true },
                        { "type": "button", "id": "cancel-edit", "label": t("Cancel", "キャンセル") },
                    ],
                },
            ],
        });
    }
    json!({
        "type": "column",
        "variant": "card",
        "name": "journal-entry",
        "spacing": "small",
        "children": [
            {
                "type": "row",
                "children": [
                    { "type": "text", "emphasis": "muted", "text": entry.time },
                    {
                        "type": "menu",
                        "icon": "more",
                        "id": format!("entry:{}", entry.id),
                        "label": t(
                            format!("Actions for {}", entry.time),
                            format!("{} の操作", entry.time),
                        ),
                        "items": [
                            { "id": "edit", "label": t("Edit", "編集") },
                            { "id": "delete", "label": t("Delete", "削除") },
                        ],
                    },
                ],
            },
            { "type": "markdown", "text": entry.text },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOURNAL: &str = "\
## 2026-12-07

- 10:31 Newest #idea
- 09:12 Earlier

## 2026-12-05

- 18:40 Older #idea #work
";

    fn today() -> i64 {
        clock::days("2026-12-07").unwrap()
    }

    /// Every text of a view, in English.
    fn texts(view: &Value, out: &mut Vec<String>) {
        match view {
            Value::Object(map) => {
                for (key, value) in map {
                    match (key.as_str(), value) {
                        ("text" | "label", Value::Object(texts)) => {
                            out.push(texts["en"].as_str().unwrap_or_default().to_owned())
                        }
                        ("text" | "label", Value::String(text)) => out.push(text.clone()),
                        _ => texts(value, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
            _ => {}
        }
    }

    fn all(view: &Value) -> Vec<String> {
        let mut out = Vec::new();
        texts(view, &mut out);
        out
    }

    #[test]
    fn entries_show_by_day_newest_first() {
        let view = render(JOURNAL, &State::default(), today(), &Value::Null);
        let texts = all(&view);
        let at = |text: &str| texts.iter().position(|found| found == text).unwrap();
        assert!(at("Today") < at("Newest #idea"));
        assert!(at("Newest #idea") < at("Earlier"));
        assert!(at("Earlier") < at("2026-12-05 Sat"));
        assert!(at("2026-12-05 Sat") < at("Older #idea #work"));
        assert!(texts.contains(&"3 entries on 2 days".to_owned()));
        assert!(texts.contains(&"#idea (2)".to_owned()));
        assert!(texts.contains(&"Entries in the last 15 weeks: 3".to_owned()));
    }

    #[test]
    fn filters_narrow_the_entries() {
        let state = State {
            tag: Some("work".into()),
            ..State::default()
        };
        let texts = all(&render(JOURNAL, &state, today(), &Value::Null));
        assert!(texts.contains(&"Older #idea #work".to_owned()));
        assert!(!texts.contains(&"Newest #idea".to_owned()));
        assert!(texts.contains(&"1 of 3 entries".to_owned()));
        assert!(texts.contains(&"Clear filters".to_owned()));
        let state = State {
            search: "EARLIER".into(),
            ..State::default()
        };
        let texts = all(&render(JOURNAL, &state, today(), &Value::Null));
        assert!(texts.contains(&"Earlier".to_owned()));
        assert!(!texts.contains(&"Older #idea #work".to_owned()));
    }

    #[test]
    fn an_empty_journal_invites_the_first_entry() {
        let texts = all(&render("", &State::default(), today(), &Value::Null));
        assert!(texts.contains(&"No entries yet. Write the first one above.".to_owned()));
        assert!(
            !texts
                .iter()
                .any(|text| text.starts_with("Entries in the last"))
        );
    }

    #[test]
    fn the_activity_has_a_square_a_day_in_the_themes_colors() {
        let counts = BTreeMap::from([(today(), 4), (today() - 1, 1)]);
        let theme = json!({ "colors": { "accent": "#112233", "border": "#445566" } });
        let svg = activity(&counts, today(), &theme);
        // Monday: the weeks before, and this week's Sunday and Monday.
        assert_eq!(svg.matches("<rect").count(), (WEEKS as usize - 1) * 7 + 2);
        assert!(svg.contains(r##"fill="#112233" fill-opacity="1""##));
        assert!(svg.contains(r##"fill="#112233" fill-opacity="0.4""##));
        assert!(svg.contains(r##"fill="#445566""##));
    }
}
