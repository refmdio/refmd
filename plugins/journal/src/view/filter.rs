//! Filtering, review ranking, and Markdown text helpers for journal entries.

use crate::clock;
use crate::entries::Entry;

use super::meta::Meta;
use super::state::{ContentType, State, Tab};

/// Thresholds for collapsing long entries with "Show more / Show less".
const COLLAPSE_MAX_LINES: usize = 6;
const COLLAPSE_MAX_CHARS: usize = 320;

fn tag_matches(entry: &Entry, wanted: &str) -> bool {
    entry
        .tags()
        .iter()
        .any(|own| own == wanted || own.starts_with(&format!("{wanted}/")))
}

pub(super) fn shown_without_day(entry: &Entry, state: &State, meta: &Meta, today: i64) -> bool {
    let archived = meta.archived.contains(&entry.id);
    match state.tab {
        Tab::Trash => return false,
        Tab::Archived => {
            if !archived {
                return false;
            }
        }
        Tab::Pinned => {
            if archived || !meta.pinned.contains(&entry.id) {
                return false;
            }
        }
        Tab::Tasks => {
            if archived || !entry.has_open_tasks() {
                return false;
            }
        }
        Tab::All | Tab::Review => {
            if archived {
                return false;
            }
        }
    }
    match state.content_type {
        ContentType::Any => {}
        ContentType::Today => {
            if clock::days(&entry.date) != Some(today) {
                return false;
            }
        }
        ContentType::ThisWeek => {
            if !clock::days(&entry.date).is_some_and(|d| d >= today - 6 && d <= today) {
                return false;
            }
        }
        ContentType::Links => {
            if !entry.has_links() {
                return false;
            }
        }
        ContentType::Images => {
            if !entry.has_images() {
                return false;
            }
        }
        ContentType::Code => {
            if !entry.has_code() {
                return false;
            }
        }
        ContentType::Tagged => {
            if entry.tags().is_empty() {
                return false;
            }
        }
        ContentType::Untagged => {
            if !entry.tags().is_empty() {
                return false;
            }
        }
    }
    let tag_ok = state.tag.as_ref().is_none_or(|tag| tag_matches(entry, tag));
    let search = state.search.trim().to_lowercase();
    tag_ok && (search.is_empty() || entry.text.to_lowercase().contains(&search))
}

pub(super) fn shown(entry: &Entry, state: &State, meta: &Meta, today: i64) -> bool {
    if !shown_without_day(entry, state, meta, today) {
        return false;
    }
    state.day.as_ref().is_none_or(|day| *day == entry.date)
}

pub(super) fn review_rank(id: &str, seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in id.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Counts `(completed, total)` GFM task items outside fenced code blocks.
pub fn task_counts(text: &str) -> (usize, usize) {
    let mut in_fence = false;
    let mut done = 0usize;
    let mut total = 0usize;
    for line in text.lines() {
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
        {
            if rest.starts_with("[ ] ") {
                total += 1;
            } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") {
                done += 1;
                total += 1;
            }
        }
    }
    (done, total)
}

/// Determines whether `text` exceeds collapse thresholds and computes its
/// cleanly truncated preview text.
pub fn collapse_entry_text(text: &str) -> (bool, String) {
    let line_count = text.lines().count();
    let char_count = text.chars().count();
    if line_count <= COLLAPSE_MAX_LINES && char_count <= COLLAPSE_MAX_CHARS {
        return (false, text.to_owned());
    }
    let mut out = String::new();
    let mut chars_used = 0usize;
    let mut in_fence: Option<(u8, usize)> = None;
    let mut in_math_block = false;
    for (idx, line) in text.lines().enumerate() {
        if idx >= COLLAPSE_MAX_LINES {
            break;
        }
        if idx > 0 {
            if chars_used + 1 >= COLLAPSE_MAX_CHARS {
                break;
            }
            out.push('\n');
            chars_used += 1;
        }
        let remaining = COLLAPSE_MAX_CHARS.saturating_sub(chars_used);
        let line_chars = line.chars().count();
        if line_chars <= remaining {
            out.push_str(line);
            chars_used += line_chars;
            let trimmed = line.trim_start();
            let leading = line.len() - trimmed.len();
            if let Some((ch, count)) = in_fence {
                let run = trimmed.bytes().take_while(|&b| b == ch).count();
                if leading <= 3 && run >= count && trimmed[run..].trim().is_empty() {
                    in_fence = None;
                }
            } else if leading <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
                let ch = trimmed.as_bytes()[0];
                let run = trimmed.bytes().take_while(|&b| b == ch).count();
                if run >= 3 && (ch != b'`' || !trimmed[run..].contains('`')) {
                    in_fence = Some((ch, run));
                    in_math_block = false;
                }
            } else if leading <= 3 && trimmed.trim_end() == "$$" {
                in_math_block = !in_math_block;
            }
        } else {
            let taken: String = line.chars().take(remaining).collect();
            out.push_str(taken.trim_end());
            break;
        }
    }
    let mut preview = out.trim_end().to_owned();
    if let Some((ch, count)) = in_fence {
        preview.push('\n');
        for _ in 0..count {
            preview.push(ch as char);
        }
        preview.push_str("\n…");
    } else if in_math_block {
        preview.push_str("\n$$\n…");
    } else {
        let last_trimmed = preview.lines().last().map_or("", str::trim);
        let is_block_delimiter = last_trimmed.starts_with("```")
            || last_trimmed.starts_with("~~~")
            || last_trimmed.starts_with("$$")
            || last_trimmed.starts_with("---")
            || last_trimmed.starts_with("***")
            || last_trimmed.starts_with("___")
            || last_trimmed.starts_with('|');
        if is_block_delimiter {
            preview.push_str("\n…");
        } else {
            preview.push('…');
        }
    }
    (true, preview)
}

/// Removes the first Markdown image `![alt](url)` from `text` so Gallery and
/// Moments cards don't duplicate the cover image already shown above the body.
pub fn strip_first_markdown_image(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'!' && bytes[i + 1] == b'[' {
            let after_bang = &text[i + 2..];
            if let Some(close_bracket) = after_bang.find("](") {
                let after_open = &after_bang[close_bracket + 2..];
                if let Some(close_paren) = after_open.find(')') {
                    let end = i + 2 + close_bracket + 2 + close_paren + 1;
                    let mut out = String::with_capacity(text.len());
                    out.push_str(text[..i].trim_end());
                    let rest = text[end..].trim_start();
                    if !out.is_empty() && !rest.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(rest);
                    return out.trim().to_owned();
                }
            }
        }
        i += 1;
    }
    text.to_owned()
}
