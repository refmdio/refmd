//! The journal's view (docs/plugins.md, section 5): data for the templates
//! in `templates/`, laid out as a quick-capture timeline. Beside the
//! entries, in a wide pane, how much has been written and the activity of
//! the last weeks on the left, and a month's calendar and the tags on the
//! right; in the middle, a search field, the box to write in, and the
//! entries newest first, each in a card, with tags shown in their text.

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
    /// The day shown, from the calendar, or all with none.
    pub day: Option<String>,
    /// The month the calendar shows, as months from the current one.
    pub month: i64,
    /// The entry being edited, and its text as typed.
    pub editing: Option<String>,
    pub edit_text: String,
    /// How many entries the timeline shows.
    pub limit: usize,
    /// The key of what the last action said, and whether it failed.
    pub message: Option<(&'static str, bool)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            draft: String::new(),
            search: String::new(),
            tag: None,
            day: None,
            month: 0,
            editing: None,
            edit_text: String::new(),
            limit: PAGE,
            message: None,
        }
    }
}

/// Whether an entry is shown with the filters.
fn shown(entry: &Entry, state: &State) -> bool {
    let tag = state
        .tag
        .as_ref()
        .is_none_or(|tag| entry.tags().iter().any(|own| own == tag));
    let day = state.day.as_ref().is_none_or(|day| *day == entry.date);
    let search = state.search.trim().to_lowercase();
    tag && day && (search.is_empty() || entry.text.to_lowercase().contains(&search))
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
    const CELL: i64 = 10;
    const STEP: i64 = 13;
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
            r#"<rect x="{}" y="{}" width="{CELL}" height="{CELL}" rx="2.5" fill="{fill}" fill-opacity="{opacity}"/>"#,
            column * STEP,
            row * STEP
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// A `data:` URL of an SVG image.
fn data_url(svg: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = svg.as_bytes();
    let mut out = String::from("data:image/svg+xml;base64,");
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The year and month `offset` months from the month of `today`.
fn month_of(today: i64, offset: i64) -> (i64, i64) {
    let date = clock::date(today);
    let year: i64 = date[..4].parse().unwrap_or(1970);
    let month: i64 = date[5..7].parse().unwrap_or(1);
    let index = year * 12 + (month - 1) + offset;
    (index.div_euclid(12), index.rem_euclid(12) + 1)
}

/// The calendar of a month: weeks of seven days from Sunday, each day with
/// how many entries it has.
fn calendar(
    today: i64,
    state: &State,
    counts: &BTreeMap<i64, usize>,
    japanese: bool,
) -> (String, Vec<Vec<Value>>) {
    let (year, month) = month_of(today, state.month);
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
            let count = counts.get(&day).copied().unwrap_or(0);
            week.push(json!({
                "date": date,
                "day": date[8..].trim_start_matches('0'),
                "in_month": (first..next).contains(&day),
                "count": count,
                "today": day == today,
                "selected": state.day.as_deref() == Some(date.as_str()),
                "label": if japanese {
                    format!("{}、メモ {count} 件", date)
                } else {
                    format!("{date}, {count} entries")
                },
            }));
            day += 1;
        }
        weeks.push(week);
    }
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let label = if japanese {
        format!("{year}年{month}月")
    } else {
        format!("{} {year}", MONTHS[(month - 1) as usize])
    };
    (label, weeks)
}

/// The data of the journal's view, whose text is `text`, on the local day
/// `today`, in `language`.
pub fn data(text: &str, state: &State, today: i64, theme: &Value, language: &str) -> Value {
    let japanese = language.starts_with("ja");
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
    let mut tag_list: Vec<(String, usize)> = tags.clone().into_iter().collect();
    tag_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let matching: Vec<&Entry> = timeline
        .iter()
        .copied()
        .filter(|entry| shown(entry, state))
        .collect();
    let entries: Vec<Value> = matching
        .iter()
        .take(state.limit)
        .map(|entry| {
            json!({
                "id": entry.id,
                "when": format!("{} {}", entry.date.replace('-', "/"), entry.time),
                "text": entry.text,
                "editing": state.editing.as_deref() == Some(entry.id.as_str()),
                "label": if japanese {
                    format!("{} {} のメモ", entry.date, entry.time)
                } else {
                    format!("Entry of {} {}", entry.date, entry.time)
                },
            })
        })
        .collect();
    let filtering = state.tag.is_some() || state.day.is_some() || !state.search.trim().is_empty();
    let filter = match (&state.tag, &state.day) {
        (Some(tag), Some(day)) => format!("#{tag} · {day}"),
        (Some(tag), None) => format!("#{tag}"),
        (None, Some(day)) => day.clone(),
        (None, None) => state.search.trim().to_owned(),
    };
    let more = matching.len().saturating_sub(state.limit).min(PAGE);
    let (month_label, weeks) = calendar(today, state, &counts, japanese);
    let weekdays: Vec<&str> = if japanese {
        vec!["日", "月", "火", "水", "木", "金", "土"]
    } else {
        vec!["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
    };
    json!({
        "draft": state.draft,
        "search": state.search,
        "edit_text": state.edit_text,
        "message": state.message.map(|(key, failed)| json!({ "key": key, "failed": failed })),
        "entries": entries,
        "total": total,
        "shown": matching.len(),
        "filtering": filtering,
        "filter": filter,
        "more": more,
        "empty": if total == 0 { "empty" } else { "no-matches" },
        "stats": {
            "entries": total,
            "tags": tags.len(),
            "days": counts.len(),
            "today": counts.get(&today).copied().unwrap_or(0),
        },
        "activity": data_url(&activity(&counts, today, theme)),
        "activity_label": if japanese {
            format!("直近 {WEEKS} 週間のメモ：{recent} 件")
        } else {
            format!("Entries in the last {WEEKS} weeks: {recent}")
        },
        "tags": tag_list
            .iter()
            .map(|(name, count)| json!({
                "name": name,
                "count": count,
                "selected": state.tag.as_deref() == Some(name.as_str()),
            }))
            .collect::<Vec<_>>(),
        "month": month_label,
        "weekdays": weekdays,
        "weeks": weeks,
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

    #[test]
    fn entries_show_newest_first_with_stats_and_tags() {
        let data = data(JOURNAL, &State::default(), today(), &Value::Null, "en");
        let whens: Vec<&str> = data["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["when"].as_str().unwrap())
            .collect();
        assert_eq!(
            whens,
            ["2026/12/07 10:31", "2026/12/07 09:12", "2026/12/05 18:40"]
        );
        assert_eq!(data["entries"][0]["text"], "Newest #idea");
        assert_eq!(
            data["stats"],
            json!({ "entries": 3, "tags": 2, "days": 2, "today": 2 })
        );
        // Tags by how often they are used.
        assert_eq!(
            data["tags"][0],
            json!({ "name": "idea", "count": 2, "selected": false })
        );
        assert_eq!(data["activity_label"], "Entries in the last 15 weeks: 3");
        assert!(
            data["activity"]
                .as_str()
                .unwrap()
                .starts_with("data:image/svg+xml;base64,")
        );
    }

    #[test]
    fn filters_narrow_the_entries() {
        let state = State {
            tag: Some("work".into()),
            ..State::default()
        };
        let data = data(JOURNAL, &state, today(), &Value::Null, "en");
        assert_eq!(data["shown"], 1);
        assert_eq!(data["filter"], "#work");
        let state = State {
            day: Some("2026-12-07".into()),
            ..State::default()
        };
        assert_eq!(
            super::data(JOURNAL, &state, today(), &Value::Null, "en")["shown"],
            2
        );
        let state = State {
            search: "older".into(),
            ..State::default()
        };
        assert_eq!(
            super::data(JOURNAL, &state, today(), &Value::Null, "en")["shown"],
            1
        );
    }

    #[test]
    fn the_calendar_shows_the_month_with_its_entries() {
        let data = data(JOURNAL, &State::default(), today(), &Value::Null, "ja");
        assert_eq!(data["month"], "2026年12月");
        let days: Vec<&Value> = data["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|week| week.as_array().unwrap())
            .filter(|day| day["in_month"] == true)
            .collect();
        assert_eq!(days.len(), 31);
        let seventh = days.iter().find(|day| day["date"] == "2026-12-07").unwrap();
        assert_eq!(seventh["count"], 2);
        assert_eq!(seventh["today"], true);
        // The month before.
        let state = State {
            month: -1,
            ..State::default()
        };
        assert_eq!(
            super::data(JOURNAL, &state, today(), &Value::Null, "en")["month"],
            "November 2026"
        );
    }

    #[test]
    fn an_empty_journal_invites_the_first_entry() {
        let data = data("", &State::default(), today(), &Value::Null, "en");
        assert_eq!(data["empty"], "empty");
        assert_eq!(data["entries"], json!([]));
    }

    #[test]
    fn the_activity_has_a_square_a_day_in_the_themes_colors() {
        let theme = json!({ "colors": { "success": "#112233", "border": "#445566" } });
        let mut counts = BTreeMap::new();
        counts.insert(today(), 1);
        let svg = activity(&counts, today(), &theme);
        assert!(svg.contains(r##"fill="#112233" fill-opacity="0.35""##));
        assert!(svg.contains(r##"fill="#445566""##));
        assert_eq!(
            svg.matches("<rect").count(),
            (WEEKS * 7 - 6 + clock::weekday(today()) as i64) as usize
        );
        assert_eq!(data_url("ab"), "data:image/svg+xml;base64,YWI=");
    }
}
