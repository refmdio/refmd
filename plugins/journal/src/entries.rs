//! A journal's entries as its document's Markdown, which the plugin reads
//! and changes in place, so that edits from several people merge as text
//! does and the journal reads as Markdown anywhere:
//!
//! ```text
//! ## 2026-12-07
//!
//! - 10:31 The newest entry of the day #idea
//!   and its second line
//! - 09:12 An earlier one
//!
//! ## 2026-12-06
//!
//! - 18:40 …
//! ```
//!
//! Days are newest first, and so are the entries of a day. An entry's later
//! lines are indented by two spaces; an empty line ends it. Other text is
//! left as it is.

use std::ops::Range;

/// A day of the journal: its date, where its heading and its section are,
/// and its entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Day {
    pub date: String,
    /// The heading's line.
    pub heading: Range<usize>,
    /// From the heading to the next day's heading, or the end.
    pub section: Range<usize>,
    pub entries: Vec<Entry>,
}

/// An entry: when it was written, by its author's clock, its text, and the
/// bytes of its lines, with their line breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub date: String,
    pub time: String,
    pub text: String,
    pub range: Range<usize>,
    /// Stable while the entry is unchanged: its date, time, and a hash of
    /// its text, and how many identical entries come before it.
    pub id: String,
}

impl Entry {
    /// The entry's tags: words of `#` followed by letters, digits, `_`,
    /// `-`, or `/`, at the start or after a space.
    pub fn tags(&self) -> Vec<String> {
        tags(&self.text)
    }

    /// Whether this entry contains at least one unchecked GFM task item
    /// (`- [ ] `, `* [ ] `, or `+ [ ] `) outside fenced code blocks.
    pub fn has_open_tasks(&self) -> bool {
        let mut in_fence = false;
        for line in self.text.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            if let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .or_else(|| trimmed.strip_prefix("+ "))
                && rest.starts_with("[ ] ")
            {
                return true;
            }
        }
        false
    }

    /// Whether this entry contains an external link, Markdown link, or wikilink.
    pub fn has_links(&self) -> bool {
        self.text.contains("https://")
            || self.text.contains("http://")
            || self.text.contains("[[")
            || self.text.contains("](")
    }

    /// Whether this entry contains an embedded Markdown image (`![alt](url)`).
    pub fn has_images(&self) -> bool {
        self.first_image().is_some()
    }

    /// Whether this entry contains inline code or a fenced code block.
    pub fn has_code(&self) -> bool {
        self.text.contains('`')
    }

    /// Extracts the first Markdown image URL (`![alt](url)`) if present.
    pub fn first_image(&self) -> Option<String> {
        let mut from = 0usize;
        while let Some(rel) = self.text[from..].find("![") {
            let start = from + rel + 2;
            if let Some(close_br) = self.text[start..].find("](") {
                let url_start = start + close_br + 2;
                if let Some(close_par) = self.text[url_start..].find(')') {
                    let url = self.text[url_start..url_start + close_par].trim();
                    if !url.is_empty() {
                        return Some(url.to_owned());
                    }
                }
            }
            from = start;
        }
        None
    }
}

/// Toggles the `target_index`-th task list checkbox (`[ ]` <-> `[x]`) outside
/// fenced code blocks inside a single entry's body text.
pub fn toggle_checkbox(text: &str, target_index: usize) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    let mut index = 0usize;
    let mut toggled = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if !in_fence
            && !toggled
            && let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .or_else(|| trimmed.strip_prefix("+ "))
        {
            let replacement = if let Some(tail) = rest.strip_prefix("[ ] ") {
                Some(("[x] ", tail))
            } else {
                rest.strip_prefix("[x] ")
                    .or_else(|| rest.strip_prefix("[X] "))
                    .map(|tail| ("[ ] ", tail))
            };
            if let Some((box_str, tail)) = replacement {
                if index == target_index {
                    let indent_len = line.len() - trimmed.len();
                    out.push_str(&line[..indent_len]);
                    out.push_str(&trimmed[..2]);
                    out.push_str(box_str);
                    out.push_str(tail);
                    toggled = true;
                    index += 1;
                    continue;
                }
                index += 1;
            }
        }
        out.push_str(line);
    }
    toggled.then_some(out)
}

/// The tags of a text.
pub fn tags(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace()) {
        let Some(tag) = word.strip_prefix('#') else {
            continue;
        };
        let tag: String = tag
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
            .collect();
        let tag = tag.trim_end_matches(['-', '/']).to_owned();
        if !tag.is_empty() && !found.contains(&tag) {
            found.push(tag);
        }
    }
    found
}

/// A day's heading: `## YYYY-MM-DD`.
fn heading_date(line: &str) -> Option<&str> {
    let date = line.strip_prefix("## ")?.trim();
    is_date(date).then_some(date)
}

fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

/// The start of an entry: `- HH:MM` and its first line.
fn entry_start(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("- ")?;
    let time = rest.get(..5)?;
    let bytes = time.as_bytes();
    let valid = bytes[2] == b':'
        && [0, 1, 3, 4]
            .iter()
            .all(|&index| bytes[index].is_ascii_digit());
    if !valid {
        return None;
    }
    let after = &rest[5..];
    match after.strip_prefix(' ') {
        Some(text) => Some((time, text)),
        None if after.is_empty() => Some((time, "")),
        None => None,
    }
}

/// The lines of `text`, each with its byte range including its line break.
fn lines(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut start = 0;
    text.split_inclusive('\n').map(move |raw| {
        let range = start..start + raw.len();
        start = range.end;
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        (range, line)
    })
}

/// A small, stable hash of a text (FNV-1a).
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// The days of a journal's text, in the order they are written.
pub fn parse(text: &str) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    let mut current: Option<Entry> = None;
    let mut seen: Vec<String> = Vec::new();
    let finish = |entry: Option<Entry>, days: &mut Vec<Day>, seen: &mut Vec<String>| {
        if let (Some(mut entry), Some(day)) = (entry, days.last_mut()) {
            let base = format!("{}T{}-{:08x}", entry.date, entry.time, hash(&entry.text));
            let repeats = seen.iter().filter(|id| **id == base).count();
            seen.push(base.clone());
            entry.id = if repeats == 0 {
                base
            } else {
                format!("{base}-{repeats}")
            };
            day.entries.push(entry);
        }
    };
    for (range, line) in lines(text) {
        if let Some(date) = heading_date(line) {
            finish(current.take(), &mut days, &mut seen);
            if let Some(day) = days.last_mut() {
                day.section.end = range.start;
            }
            days.push(Day {
                date: date.to_owned(),
                heading: range.clone(),
                section: range.start..text.len(),
                entries: Vec::new(),
            });
            continue;
        }
        if let Some(entry) = current.as_mut()
            && let Some(more) = line.strip_prefix("  ")
        {
            entry.text.push('\n');
            entry.text.push_str(more);
            entry.range.end = range.end;
            continue;
        }
        finish(current.take(), &mut days, &mut seen);
        if let (Some((time, first)), Some(day)) = (entry_start(line), days.last()) {
            current = Some(Entry {
                date: day.date.clone(),
                time: time.to_owned(),
                text: first.to_owned(),
                range,
                id: String::new(),
            });
        }
    }
    finish(current.take(), &mut days, &mut seen);
    days
}

/// Every entry, newest first: by date, then time, then where it is written.
pub fn timeline(days: &[Day]) -> Vec<&Entry> {
    let mut entries: Vec<&Entry> = days.iter().flat_map(|day| &day.entries).collect();
    entries.sort_by(|a, b| {
        (b.date.as_str(), b.time.as_str())
            .cmp(&(a.date.as_str(), a.time.as_str()))
            .then(a.range.start.cmp(&b.range.start))
    });
    entries
}

/// An entry's text as its lines: the first after the time, the rest
/// indented, with trailing spaces and empty lines at either end removed.
pub fn format_entry(time: &str, text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let first = lines.iter().position(|line| !line.is_empty())?;
    let last = lines.iter().rposition(|line| !line.is_empty())?;
    let mut out = format!("- {time} {}\n", lines[first].trim_start());
    for line in &lines[first + 1..=last] {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

/// An edit of the document's text: replace `range` with `insert`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub insert: String,
}

/// Adds an entry written at `date` and `time`: first in its day's section,
/// or in a new section before the days that are older.
pub fn add(text: &str, date: &str, time: &str, entry: &str) -> Option<Edit> {
    let entry = format_entry(time, entry)?;
    let days = parse(text);
    if let Some(day) = days.iter().find(|day| day.date == date) {
        let at = match day.entries.first() {
            Some(first) => first.range.start,
            None => after_blank_lines(text, day.heading.end),
        };
        let insert = if day.entries.is_empty() && at == text.len() && !text.ends_with("\n\n") {
            format!("\n{entry}")
        } else {
            entry
        };
        return Some(Edit {
            range: at..at,
            insert,
        });
    }
    let section = format!("## {date}\n\n{entry}");
    match days.iter().find(|day| day.date.as_str() < date) {
        Some(older) => Some(Edit {
            range: older.heading.start..older.heading.start,
            insert: format!("{section}\n"),
        }),
        None => {
            // After everything else, set off by an empty line.
            let at = text.len();
            let lead = match text {
                "" => "",
                text if text.ends_with("\n\n") => "",
                text if text.ends_with('\n') => "\n",
                _ => "\n\n",
            };
            Some(Edit {
                range: at..at,
                insert: format!("{lead}{section}"),
            })
        }
    }
}

/// The position after the line break at `at` and any empty lines after it.
fn after_blank_lines(text: &str, mut at: usize) -> usize {
    while let Some(rest) = text.get(at..) {
        let line_end = rest.find('\n').map_or(text.len(), |end| at + end + 1);
        if text[at..line_end].trim().is_empty() && line_end > at {
            at = line_end;
        } else {
            break;
        }
    }
    at
}

/// Validates a `HH:MM` 24-hour clock string (`00:00`..=`23:59`).
pub fn is_valid_time(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let Ok(hour) = raw[0..2].parse::<u8>() else {
        return false;
    };
    let Ok(min) = raw[3..5].parse::<u8>() else {
        return false;
    };
    hour <= 23 && min <= 59
}

/// Replaces the text of the entry `id`, keeping when it was written.
pub fn replace(text: &str, id: &str, entry: &str) -> Option<Edit> {
    replace_with_time(text, id, None, entry)
}

/// Replaces the text and optionally the `HH:MM` timestamp of entry `id`.
pub fn replace_with_time(text: &str, id: &str, time: Option<&str>, entry: &str) -> Option<Edit> {
    let days = parse(text);
    let found = days
        .iter()
        .flat_map(|day| &day.entries)
        .find(|e| e.id == id)?;
    let effective_time = time
        .map(str::trim)
        .filter(|t| is_valid_time(t))
        .unwrap_or(&found.time);
    Some(Edit {
        range: found.range.clone(),
        insert: format_entry(effective_time, entry)?,
    })
}

/// Removes the entry `id`, and its day's heading when nothing else is left
/// in the day.
pub fn remove(text: &str, id: &str) -> Option<Edit> {
    let days = parse(text);
    let day = days
        .iter()
        .find(|day| day.entries.iter().any(|entry| entry.id == id))?;
    let entry = day.entries.iter().find(|entry| entry.id == id)?;
    let rest_is_blank = text[day.heading.end..entry.range.start].trim().is_empty()
        && text[entry.range.end..day.section.end].trim().is_empty();
    let range = if day.entries.len() == 1 && rest_is_blank {
        day.section.clone()
    } else {
        entry.range.clone()
    };
    Some(Edit {
        range,
        insert: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edit: &Edit) -> String {
        format!(
            "{}{}{}",
            &text[..edit.range.start],
            edit.insert,
            &text[edit.range.end..]
        )
    }

    const JOURNAL: &str = "\
Notes before the days.

## 2026-12-07

- 10:31 Newest #idea
  second line
- 09:12 Earlier

## 2026-12-06

- 18:40 Yesterday's #idea #work/q4
";

    #[test]
    fn days_and_entries_are_read_from_the_markdown() {
        let days = parse(JOURNAL);
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, "2026-12-07");
        let first = &days[0].entries[0];
        assert_eq!(
            (first.time.as_str(), first.text.as_str()),
            ("10:31", "Newest #idea\nsecond line")
        );
        assert_eq!(
            &JOURNAL[first.range.clone()],
            "- 10:31 Newest #idea\n  second line\n"
        );
        assert_eq!(days[1].entries[0].tags(), ["idea", "work/q4"]);
        assert_eq!(
            timeline(&days)
                .iter()
                .map(|entry| entry.time.as_str())
                .collect::<Vec<_>>(),
            ["10:31", "09:12", "18:40"]
        );
        // Ids are stable and tell identical entries apart.
        assert_eq!(parse(JOURNAL)[0].entries[0].id, first.id);
        let twice = "## 2026-12-07\n\n- 10:00 Same\n- 10:00 Same\n";
        let ids: Vec<String> = parse(twice)[0]
            .entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn tags_are_words_after_a_hash() {
        assert_eq!(
            tags("Plan #idea, and #日本語 but not a#b or ## or #-"),
            ["idea", "日本語"]
        );
    }

    #[test]
    fn an_entry_goes_first_in_its_day() {
        let added = apply(
            JOURNAL,
            &add(JOURNAL, "2026-12-07", "11:05", "Later\n\n second\n").unwrap(),
        );
        assert!(
            added.contains("## 2026-12-07\n\n- 11:05 Later\n  \n   second\n- 10:31 Newest"),
            "{added}"
        );
        // A new day goes before the older ones, after other text.
        let added = apply(
            JOURNAL,
            &add(JOURNAL, "2026-12-08", "08:00", "Tomorrow").unwrap(),
        );
        assert!(
            added.starts_with(
                "Notes before the days.\n\n## 2026-12-08\n\n- 08:00 Tomorrow\n\n## 2026-12-07"
            ),
            "{added}"
        );
        // An empty journal, and a journal of other text.
        assert_eq!(
            apply("", &add("", "2026-12-07", "10:00", "First").unwrap()),
            "## 2026-12-07\n\n- 10:00 First\n"
        );
        assert_eq!(
            apply(
                "Hello",
                &add("Hello", "2026-12-07", "10:00", "First").unwrap()
            ),
            "Hello\n\n## 2026-12-07\n\n- 10:00 First\n"
        );
        // Nothing to add.
        assert_eq!(add(JOURNAL, "2026-12-07", "10:00", "  \n "), None);
        // An added entry reads back.
        let text = apply("", &add("", "2026-12-07", "10:00", "One").unwrap());
        let text = apply(&text, &add(&text, "2026-12-07", "10:05", "Two").unwrap());
        let days = parse(&text);
        assert_eq!(days[0].entries.len(), 2);
        assert_eq!(days[0].entries[0].text, "Two");
    }

    #[test]
    fn entries_are_replaced_and_removed_in_place() {
        let days = parse(JOURNAL);
        let id = days[0].entries[1].id.clone();
        let replaced = apply(JOURNAL, &replace(JOURNAL, &id, "Earlier, edited").unwrap());
        assert!(
            replaced.contains("- 09:12 Earlier, edited\n\n## 2026-12-06"),
            "{replaced}"
        );
        let removed = apply(JOURNAL, &remove(JOURNAL, &id).unwrap());
        assert!(
            removed.contains("second line\n\n## 2026-12-06"),
            "{removed}"
        );
        // The last entry of a day takes its heading with it.
        let id = days[1].entries[0].id.clone();
        let removed = apply(JOURNAL, &remove(JOURNAL, &id).unwrap());
        assert!(removed.ends_with("- 09:12 Earlier\n\n"), "{removed}");
        assert!(!removed.contains("2026-12-06"));
        // An entry changed elsewhere is not found.
        assert_eq!(replace(JOURNAL, "2026-12-07T09:12-00000000", "x"), None);
    }
}
