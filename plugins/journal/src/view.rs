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

/// When an entry was written, as its card's header says: the time today,
/// Yesterday and the time, or the date and the time.
fn when(entry: &Entry, today: i64) -> Value {
    match clock::days(&entry.date) {
        Some(day) if day == today => Value::String(entry.time.clone()),
        Some(day) if day == today - 1 => t(
            format!("Yesterday {}", entry.time),
            format!("昨日 {}", entry.time),
        ),
        _ => Value::String(format!("{} {}", entry.date, entry.time)),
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

/// The activity of the last weeks as an image: a rounded square for each
/// day, the fuller the more entries it has, the weeks from left to right
/// ending with this one, in the theme's colors.
pub fn activity(counts: &BTreeMap<i64, usize>, today: i64, theme: &Value) -> String {
    const CELL: i64 = 11;
    const STEP: i64 = 14;
    let fill = color(theme, "success", color(theme, "accent", "#5e81ac"));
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
            0 => (empty, 0.6),
            1 => (fill, 0.35),
            2 | 3 => (fill, 0.65),
            _ => (fill, 1.0),
        };
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{CELL}" height="{CELL}" rx="3" fill="{fill}" fill-opacity="{opacity}"/>"#,
            column * STEP,
            row * STEP
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// A number and what it counts, side by side with the others.
fn stat(value: usize, label: Value) -> Value {
    json!({
        "type": "column",
        "spacing": "small",
        "name": "journal-stat",
        "children": [
            { "type": "heading", "name": "journal-stat-value", "text": value.to_string() },
            { "type": "text", "name": "journal-stat-label", "emphasis": "muted", "text": label },
        ],
    })
}

/// The view of a journal whose text is `text`, on the local day `today`:
/// the box to write in, how much has been written, the filters, and the
/// entries, newest first, each in a card.
pub fn render(text: &str, state: &State, today: i64, theme: &Value) -> Value {
    let days = entries::parse(text);
    let timeline = entries::timeline(&days);
    let total = timeline.len();

    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    let mut tags: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &timeline {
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

    let mut children = vec![composer(state)];
    if total > 0 {
        children.push(json!({
            "type": "column",
            "name": "journal-overview",
            "children": [
                {
                    "type": "row",
                    "name": "journal-stats",
                    "children": [
                        stat(total, t("entries", "メモ")),
                        stat(tags.len(), t("tags", "タグ")),
                        stat(counts.len(), t("days", "日")),
                    ],
                },
                {
                    "type": "image",
                    "name": "journal-activity",
                    "svg": activity(&counts, today, theme),
                    "label": t(
                        format!("Entries in the last {WEEKS} weeks: {recent}"),
                        format!("直近 {WEEKS} 週間のメモ：{recent} 件"),
                    ),
                },
            ],
        }));
        children.push(filters(&tags, state));
    }

    let matching: Vec<&Entry> = timeline
        .iter()
        .copied()
        .filter(|entry| shown(entry, state))
        .collect();
    if state.tag.is_some() || !state.search.trim().is_empty() {
        children.push(json!({
            "type": "text",
            "name": "journal-count",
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
            "name": "journal-empty",
            "emphasis": "muted",
            "text": t(
                "No entries yet. Write the first one above.",
                "まだメモはありません。上の欄に書き留めてみましょう。",
            ),
        }));
    }
    children.extend(
        matching
            .iter()
            .take(state.limit)
            .map(|entry| entry_card(entry, state, today)),
    );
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
    json!({ "type": "column", "name": "journal", "spacing": "large", "children": children })
}

/// The box a new entry is written in, with what to do below it.
fn composer(state: &State) -> Value {
    let mut bar = vec![json!({
        "type": "text",
        "name": "journal-hint",
        "emphasis": "muted",
        "text": t("Markdown and #tags", "Markdown と #タグ が使えます"),
    })];
    if let Some((message, failed)) = &state.message {
        bar[0] = json!({
            "type": "text",
            "name": "journal-hint",
            "emphasis": if *failed { "error" } else { "muted" },
            "text": message,
        });
    }
    bar.push(json!({
        "type": "button",
        "id": "add",
        "label": t("Save", "保存"),
        "primary": true,
    }));
    json!({
        "type": "column",
        "spacing": "small",
        "name": "journal-composer",
        "children": [
            {
                "type": "input",
                "id": "draft",
                "label": t("New entry", "新しいメモ"),
                "label_hidden": true,
                "value": state.draft,
                "placeholder": t("What's on your mind?", "いま考えていること"),
                "multiline": true,
                "rows": 3,
            },
            { "type": "row", "name": "journal-composer-bar", "children": bar },
        ],
    })
}

/// The text and the tag the entries are filtered by.
fn filters(tags: &BTreeMap<String, usize>, state: &State) -> Value {
    let mut options = vec![json!({ "value": "", "label": t("All", "すべて") })];
    options.extend(
        tags.iter()
            .map(|(tag, count)| json!({ "value": tag, "label": format!("#{tag} {count}") })),
    );
    let mut children = vec![json!({
        "type": "input",
        "id": "search",
        "label": t("Search entries", "メモを検索"),
        "label_hidden": true,
        "value": state.search,
        "placeholder": t("Search entries", "メモを検索"),
    })];
    if !tags.is_empty() {
        children.push(json!({
            "type": "select",
            "id": "tag",
            "label": t("Tag", "タグ"),
            "label_hidden": true,
            "value": state.tag.clone().unwrap_or_default(),
            "options": options,
        }));
    }
    if state.tag.is_some() || !state.search.trim().is_empty() {
        children.push(json!({
            "type": "row",
            "children": [{
                "type": "button",
                "id": "clear",
                "label": t("Clear filters", "絞り込みを解除"),
            }],
        }));
    }
    json!({ "type": "column", "spacing": "small", "name": "journal-filters", "children": children })
}

/// An entry's card: when it was written and its menu, over its text as
/// Markdown; or, while it is edited, a box with its text.
fn entry_card(entry: &Entry, state: &State, today: i64) -> Value {
    let header = |end: Value| {
        json!({
            "type": "row",
            "name": "journal-entry-header",
            "children": [
                {
                    "type": "text",
                    "name": "journal-entry-time",
                    "emphasis": "muted",
                    "text": when(entry, today),
                },
                end,
            ],
        })
    };
    if state.editing.as_deref() == Some(entry.id.as_str()) {
        return json!({
            "type": "column",
            "name": "journal-entry",
            "spacing": "small",
            "children": [
                header(json!({ "type": "row", "children": [] })),
                {
                    "type": "input",
                    "id": "edit-text",
                    "label": t(
                        format!("Entry of {} {}", entry.date, entry.time),
                        format!("{} {} のメモ", entry.date, entry.time),
                    ),
                    "label_hidden": true,
                    "value": state.edit_text,
                    "multiline": true,
                    "rows": 4,
                },
                {
                    "type": "row",
                    "name": "journal-entry-actions",
                    "children": [
                        { "type": "button", "id": "cancel-edit", "label": t("Cancel", "キャンセル") },
                        { "type": "button", "id": "save-edit", "label": t("Save", "保存"), "primary": true },
                    ],
                },
            ],
        });
    }
    json!({
        "type": "column",
        "name": "journal-entry",
        "spacing": "small",
        "children": [
            header(json!({
                "type": "menu",
                "icon": "more",
                "id": format!("entry:{}", entry.id),
                "label": t(
                    format!("Actions for the entry of {} {}", entry.date, entry.time),
                    format!("{} {} のメモの操作", entry.date, entry.time),
                ),
                "items": [
                    { "id": "edit", "label": t("Edit", "編集") },
                    { "id": "delete", "label": t("Delete", "削除") },
                ],
            })),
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
    fn entries_show_newest_first_in_cards() {
        let view = render(JOURNAL, &State::default(), today(), &Value::Null);
        let texts = all(&view);
        let at = |text: &str| texts.iter().position(|found| found == text).unwrap();
        assert!(at("10:31") < at("Newest #idea"));
        assert!(at("Newest #idea") < at("09:12"));
        assert!(at("09:12") < at("Earlier"));
        assert!(at("Earlier") < at("2026-12-05 18:40"));
        assert!(at("2026-12-05 18:40") < at("Older #idea #work"));
        // Entries, tags, and days.
        assert!(at("3") < at("entries") && at("entries") < at("tags") && at("tags") < at("days"));
        assert!(texts.contains(&"#idea 2".to_owned()));
        assert!(texts.contains(&"Entries in the last 15 weeks: 3".to_owned()));
        // Yesterday is named so.
        let yesterday = "## 2026-12-06\n\n- 21:00 Late\n";
        let texts = all(&render(yesterday, &State::default(), today(), &Value::Null));
        assert!(texts.contains(&"Yesterday 21:00".to_owned()));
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
        assert!(svg.contains(r##"fill="#112233" fill-opacity="0.35""##));
        assert!(svg.contains(r##"fill="#445566""##));
    }
}
