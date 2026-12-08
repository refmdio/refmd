//! Markdown lists and block quotes in the source editor: Enter continues the
//! item the caret is in, Enter in an empty item ends the list, and Tab and
//! Shift+Tab indent and outdent an item. Each is one edit of the text, as
//! typing is, so collaborators merge it like any other change.

use std::ops::Range;

use gpui_kit::{App, Entity, Window};

/// The keys that act on Markdown lists and quotes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Indent,
    Outdent,
}

/// Applies `key` to the list item or quote at the caret of `input` as one
/// edit, which one undo takes back; `false` where the key does what it does
/// elsewhere: outside lists, with text selected, or while an input method
/// composes text.
pub fn apply<T: super::text_input::TextInput>(
    input: &Entity<T>,
    key: Key,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let state = input.read(cx);
    let selection = state.selected_range();
    if state.is_composing() || !selection.is_empty() {
        return false;
    }
    let text = state.value().to_string();
    let caret = selection.start.min(text.len());
    if !text.is_char_boundary(caret) {
        return false;
    }
    let edit = match key {
        Key::Enter => enter(&text, caret),
        Key::Indent => indent(&text, caret, false),
        Key::Outdent => indent(&text, caret, true),
    };
    let Some(edit) = edit else {
        return false;
    };
    if edit.range.is_empty() && edit.text.is_empty() {
        // Nothing to change, such as outdenting an item at the top.
        return true;
    }
    input.update(cx, |input, cx| {
        input.set_selected_range(edit.range.clone(), cx);
        input.replace(edit.text.clone().into(), window, cx);
        input.set_selected_range(edit.caret..edit.caret, cx);
    });
    true
}

/// An edit of the text: what replaces `range` (byte offsets), and where the
/// caret goes afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub caret: usize,
}

/// What a line starts with that a following line continues.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Prefix {
    /// The leading spaces and tabs.
    indent: usize,
    /// The marker after the indentation, with its trailing space: `- `,
    /// `1. `, `- [x] `, or `> > `.
    marker: String,
    /// The marker of the next item: `2. ` after `1. `, `- [ ] ` after a task.
    next: String,
    /// Whether it is a list item, which Tab can indent; a block quote is not.
    item: bool,
}

impl Prefix {
    fn len(&self) -> usize {
        self.indent + self.marker.len()
    }
}

/// The prefix of `line`, if it is a list item or a quoted line.
fn prefix(line: &str) -> Option<Prefix> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    if rest.starts_with('>') {
        let mut marker = String::new();
        let mut tail = rest;
        while let Some(after) = tail.strip_prefix('>') {
            marker.push('>');
            let spaces = after.len() - after.trim_start_matches(' ').len();
            let spaces = spaces.min(1);
            marker.push_str(&after[..spaces]);
            tail = &after[spaces..];
        }
        if !marker.ends_with(' ') {
            marker.push(' ');
            // `>text` continues as `> `, with the space the line lacks.
            return Some(Prefix {
                indent,
                next: marker.clone(),
                marker: marker.trim_end().to_owned(),
                item: false,
            });
        }
        return Some(Prefix {
            indent,
            next: marker.clone(),
            marker,
            item: false,
        });
    }
    let bytes = rest.as_bytes();
    let (bullet, next_bullet) = match bytes.first() {
        Some(b'-' | b'*' | b'+') if bytes.get(1) == Some(&b' ') => {
            let marker = &rest[..2];
            (marker.to_owned(), marker.to_owned())
        }
        Some(b'0'..=b'9') => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let delimiter = bytes.get(digits).copied();
            if digits > 9
                || !matches!(delimiter, Some(b'.' | b')'))
                || bytes.get(digits + 1) != Some(&b' ')
            {
                return None;
            }
            let number: u64 = rest[..digits].parse().ok()?;
            let delimiter = delimiter? as char;
            (
                rest[..digits + 2].to_owned(),
                format!("{}{delimiter} ", number + 1),
            )
        }
        _ => return None,
    };
    let after = &rest[bullet.len()..];
    // A task: `[ ] `, `[x] `, or `[X] ` after the bullet.
    let task = ["[ ] ", "[x] ", "[X] "]
        .into_iter()
        .find(|box_| after.starts_with(box_));
    let (marker, next) = match task {
        Some(box_) => (format!("{bullet}{box_}"), format!("{next_bullet}[ ] ")),
        None => (bullet, next_bullet),
    };
    Some(Prefix {
        indent,
        marker,
        next,
        item: true,
    })
}

/// The line around byte offset `at`: its start and end, without the newline.
fn line_at(text: &str, at: usize) -> (usize, usize) {
    let start = text[..at].rfind('\n').map_or(0, |index| index + 1);
    let end = text[at..].find('\n').map_or(text.len(), |index| at + index);
    (start, end)
}

/// Returns `(indent_bytes, fence_char, fence_count, info_trimmed)` if `line`
/// is a Markdown code fence delimiter (` ``` ` or `~~~`).
fn fence_line(line: &str) -> Option<(usize, u8, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let ch = *trimmed.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    if ch == b'`' && rest.contains('`') {
        return None;
    }
    Some((indent, ch, count, rest))
}

/// Whether `prefix_text` (everything before the current line) ends inside an
/// unclosed fenced code block.
fn inside_open_fence(prefix_text: &str) -> bool {
    let mut open: Option<(u8, usize)> = None;
    for raw in prefix_text.split('\n') {
        let line = raw.trim_end_matches('\r');
        if let Some((ch, count)) = open {
            if let Some((_, c, n, rest)) = fence_line(line)
                && c == ch
                && n >= count
                && rest.is_empty()
            {
                open = None;
            }
        } else if let Some((_, ch, count, _)) = fence_line(line) {
            open = Some((ch, count));
        }
    }
    open.is_some()
}

/// Whether `suffix_text` (everything after the current line) already contains
/// a matching closing fence.
fn has_closing_fence(suffix_text: &str, ch: u8, count: usize) -> bool {
    for raw in suffix_text.split('\n').skip(1) {
        let line = raw.trim_end_matches('\r');
        if let Some((_, c, n, rest)) = fence_line(line) {
            return c == ch && n >= count && rest.is_empty();
        }
    }
    false
}

/// Auto-closes a freshly typed 3-character code fence (`` ``` `` or `~~~`)
/// immediately on the 3rd delimiter character, inserting `\n<indent><fence>`
/// after the caret while keeping the caret on the opening fence line (so the
/// user can type an optional language tag and press Enter to enter the block).
pub fn auto_close_fence_on_type(
    prev_len: usize,
    current: &str,
    cursor: usize,
) -> Option<(String, usize)> {
    // Only trigger on a single inserted ASCII character (not deletion/paste).
    if current.len() != prev_len + 1 || cursor == 0 || cursor > current.len() {
        return None;
    }
    let ch = current.as_bytes()[cursor - 1];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let (start, end) = line_at(current, cursor);
    if cursor != end {
        return None;
    }
    let line = &current[start..end];
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let target = if ch == b'`' { "```" } else { "~~~" };
    if trimmed != target {
        return None;
    }
    if inside_open_fence(&current[..start]) || has_closing_fence(&current[end..], ch, 3) {
        return None;
    }
    let mut out = String::with_capacity(current.len() + indent + 4);
    out.push_str(&current[..cursor]);
    out.push('\n');
    out.push_str(&line[..indent]);
    out.push_str(target);
    out.push_str(&current[cursor..]);
    Some((out, cursor))
}

/// Enter at byte offset `caret`: auto-closes an unclosed fenced code block
/// (` ``` ` / ` ```lang ` / `~~~`), or continues/ends a list item or quote.
/// `None` where Enter only breaks the line.
pub fn enter(text: &str, caret: usize) -> Option<Edit> {
    let (start, end) = line_at(text, caret);
    let line = &text[start..end];
    if caret == end
        && let Some((indent, ch, count, _)) = fence_line(line)
        && !inside_open_fence(&text[..start])
        && !has_closing_fence(&text[end..], ch, count)
    {
        let fence: String = std::iter::repeat_n(ch as char, count).collect();
        let inserted = format!("\n\n{}{fence}", &line[..indent]);
        return Some(Edit {
            range: caret..caret,
            caret: caret + 1,
            text: inserted,
        });
    }
    let prefix = prefix(line)?;
    if caret < start + prefix.len() {
        return None;
    }
    if line[prefix.len()..].trim().is_empty() {
        // An empty item: the list ends here. After a line of text, a blank
        // line separates what comes next from the list.
        let after_text = start > 0
            && !text[..start - 1]
                .rsplit('\n')
                .next()
                .unwrap_or("")
                .trim()
                .is_empty();
        let separator = if after_text { "\n" } else { "" };
        return Some(Edit {
            range: start..end,
            text: separator.to_owned(),
            caret: start + separator.len(),
        });
    }
    let continued = format!("\n{}{}", &line[..prefix.indent], prefix.next);
    Some(Edit {
        range: caret..caret,
        caret: caret + continued.len(),
        text: continued,
    })
}

/// Tab (or Shift+Tab when `outdent`) at byte offset `caret`: the item moved
/// by the width of its own marker, which places it under the item above.
/// `None` outside list items, where Tab does what it does elsewhere; an
/// edit that changes nothing for an item that cannot be outdented further.
pub fn indent(text: &str, caret: usize, outdent: bool) -> Option<Edit> {
    let (start, end) = line_at(text, caret);
    let line = &text[start..end];
    let prefix = prefix(line).filter(|prefix| prefix.item)?;
    // The width of the bullet or number with its space, without a task box.
    let width = prefix
        .marker
        .find(' ')
        .map_or(prefix.marker.len(), |space| space + 1);
    if !outdent {
        return Some(Edit {
            range: start..start,
            text: " ".repeat(width),
            caret: caret + width,
        });
    }
    let leading = &line[..prefix.indent];
    let removed = if leading.starts_with('\t') {
        1
    } else {
        leading
            .bytes()
            .take_while(|byte| *byte == b' ')
            .count()
            .min(width)
    };
    Some(Edit {
        range: start..start + removed,
        text: String::new(),
        caret: caret.saturating_sub(removed).max(start),
    })
}

#[cfg(test)]
mod tests {
    use super::{Edit, enter, indent};

    /// `text` after `edit`, with `|` at its caret.
    fn apply(text: &str, edit: Option<Edit>) -> Option<String> {
        let edit = edit?;
        let mut result = text.to_owned();
        result.replace_range(edit.range, &edit.text);
        result.insert(edit.caret, '|');
        Some(result)
    }

    /// Enter at the `|` of `text`.
    fn press_enter(text: &str) -> Option<String> {
        let caret = text.find('|').unwrap();
        let text = text.replace('|', "");
        apply(&text, enter(&text, caret))
    }

    fn press_tab(text: &str, outdent: bool) -> Option<String> {
        let caret = text.find('|').unwrap();
        let text = text.replace('|', "");
        apply(&text, indent(&text, caret, outdent))
    }

    #[test]
    fn enter_continues_bullets_numbers_tasks_and_quotes() {
        assert_eq!(press_enter("- one|").as_deref(), Some("- one\n- |"));
        assert_eq!(press_enter("* one|").as_deref(), Some("* one\n* |"));
        assert_eq!(press_enter("+ one|").as_deref(), Some("+ one\n+ |"));
        assert_eq!(press_enter("  - two|").as_deref(), Some("  - two\n  - |"));
        assert_eq!(press_enter("1. one|").as_deref(), Some("1. one\n2. |"));
        assert_eq!(press_enter("9) nine|").as_deref(), Some("9) nine\n10) |"));
        assert_eq!(
            press_enter("- [x] done|").as_deref(),
            Some("- [x] done\n- [ ] |")
        );
        assert_eq!(press_enter("> quoted|").as_deref(), Some("> quoted\n> |"));
        assert_eq!(press_enter("> > deep|").as_deref(), Some("> > deep\n> > |"));
        // In the middle of an item, the rest moves to the new item.
        assert_eq!(press_enter("- one| two").as_deref(), Some("- one\n- | two"));
        // Only the line with the caret counts.
        assert_eq!(
            press_enter("Intro\n\n- a|\n- b").as_deref(),
            Some("Intro\n\n- a\n- |\n- b")
        );
    }

    #[test]
    fn enter_on_an_empty_item_ends_the_list() {
        assert_eq!(press_enter("- one\n- |").as_deref(), Some("- one\n\n|"));
        assert_eq!(press_enter("1. one\n2. |").as_deref(), Some("1. one\n\n|"));
        assert_eq!(press_enter("> a\n> |").as_deref(), Some("> a\n\n|"));
        assert_eq!(
            press_enter("- a\n- |\n- b").as_deref(),
            Some("- a\n\n|\n- b")
        );
        assert_eq!(press_enter("- [ ] |").as_deref(), Some("|"));
        assert_eq!(press_enter("> |").as_deref(), Some("|"));
        assert_eq!(press_enter("  - |").as_deref(), Some("|"));
    }

    #[test]
    fn enter_elsewhere_is_left_to_the_editor() {
        assert_eq!(press_enter("Plain text|"), None);
        assert_eq!(press_enter("-not a list|"), None);
        assert_eq!(press_enter("1.5 kg|"), None);
        assert_eq!(press_enter("12345678901. huge|"), None);
        // Before the item's text, Enter breaks the line as usual.
        assert_eq!(press_enter("|- one"), None);
        assert_eq!(press_enter("-| one"), None);
        assert_eq!(press_enter("|"), None);
    }

    #[test]
    fn tab_indents_and_shift_tab_outdents_items() {
        assert_eq!(
            press_tab("- a\n- b|", false).as_deref(),
            Some("- a\n  - b|")
        );
        assert_eq!(
            press_tab("1. a\n2. b|", false).as_deref(),
            Some("1. a\n   2. b|")
        );
        assert_eq!(press_tab("- [ ] t|", false).as_deref(), Some("  - [ ] t|"));
        assert_eq!(press_tab("  - b|", true).as_deref(), Some("- b|"));
        assert_eq!(press_tab("\t- b|", true).as_deref(), Some("- b|"));
        assert_eq!(press_tab("    - b|", true).as_deref(), Some("  - b|"));
        // An item at the top stays where it is, and Tab does nothing else.
        assert_eq!(press_tab("- b|", true).as_deref(), Some("- b|"));
        // Outside list items, Tab is left to the editor; quotes included.
        assert_eq!(press_tab("Plain|", false), None);
        assert_eq!(press_tab("> quote|", false), None);
    }

    #[test]
    fn edits_keep_to_character_boundaries() {
        assert_eq!(press_enter("- 日本語|").as_deref(), Some("- 日本語\n- |"));
        assert_eq!(
            press_tab("- 日本|語", false).as_deref(),
            Some("  - 日本|語")
        );
    }

    #[test]
    fn auto_closes_unclosed_code_fences_on_enter() {
        assert_eq!(
            press_enter("```rust|").as_deref(),
            Some("```rust\n|\n```")
        );
        assert_eq!(press_enter("```|").as_deref(), Some("```\n|\n```"));
        assert_eq!(
            press_enter("  ~~~mermaid|").as_deref(),
            Some("  ~~~mermaid\n|\n  ~~~")
        );
        // Do not auto-close on a closing fence or when already closed below.
        assert_eq!(press_enter("```rust\nfn a() {}\n```|"), None);
        assert_eq!(press_enter("```rust|\nfn a() {}\n```"), None);
    }

    #[test]
    fn auto_closes_code_fence_immediately_on_third_backtick() {
        use super::auto_close_fence_on_type;
        let (out, caret) = auto_close_fence_on_type(2, "```", 3).unwrap();
        assert_eq!(out, "```\n```");
        assert_eq!(caret, 3);

        let (out, caret) = auto_close_fence_on_type(4, "  ~~~", 5).unwrap();
        assert_eq!(out, "  ~~~\n  ~~~");
        assert_eq!(caret, 5);

        // Typing the closing fence must not auto-close again.
        assert_eq!(
            auto_close_fence_on_type(15, "```rust\ncode\n```", 16),
            None
        );
        // Deleting a 4th backtick back down to 3 must not trigger.
        assert_eq!(auto_close_fence_on_type(4, "```", 3), None);
    }
}
