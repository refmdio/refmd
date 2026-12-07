//! What a document's Markdown is made of, as plugins query it
//! (docs/plugins.md, section 2.6): its headings and its task list items,
//! read line by line outside code blocks and front matter, as the clients'
//! outline reads headings.

/// A heading: its level, 1 to 6, its text, and the byte offset of its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub offset: usize,
}

/// A task list item: its text, whether it is done, the byte offset of its
/// line, and the line's number from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub text: String,
    pub done: bool,
    pub offset: usize,
    pub line: usize,
}

/// The lines of `text` outside front matter and fenced code blocks: each
/// line without its ending, its byte offset, and its number from 0.
fn prose_lines(text: &str) -> impl Iterator<Item = (&str, usize, usize)> {
    let start = crate::front_matter::end(text).unwrap_or(0);
    let mut offset = 0;
    let mut fence: Option<(char, usize)> = None;
    text.split_inclusive('\n')
        .enumerate()
        .filter_map(move |(number, line)| {
            let at = offset;
            offset += line.len();
            if at < start {
                return None;
            }
            let content = line.trim_end_matches(['\n', '\r']);
            if let Some(marker) = fence_marker(content) {
                match fence {
                    None => fence = Some(marker),
                    Some((character, length)) if marker.0 == character && marker.1 >= length => {
                        fence = None;
                    }
                    Some(_) => {}
                }
                return None;
            }
            fence.is_none().then_some((content, at, number))
        })
}

/// The character and length of a code fence that a line opens or closes.
fn fence_marker(line: &str) -> Option<(char, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let character = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let length = rest.chars().take_while(|c| *c == character).count();
    (length >= 3).then_some((character, length))
}

/// The ATX headings of `text`: `#` to `######` followed by a space.
pub fn headings(text: &str) -> Vec<Heading> {
    prose_lines(text)
        .filter_map(|(line, offset, _)| {
            let indent = line.len() - line.trim_start_matches(' ').len();
            if indent > 3 {
                return None;
            }
            let rest = &line[indent..];
            let level = rest.chars().take_while(|c| *c == '#').count();
            if !(1..=6).contains(&level) {
                return None;
            }
            let after = &rest[level..];
            if !after.is_empty() && !after.starts_with([' ', '\t']) {
                return None;
            }
            // Without a closing sequence of `#`.
            let mut text = after.trim();
            let trimmed = text.trim_end_matches('#');
            if trimmed.is_empty() || trimmed.ends_with([' ', '\t']) {
                text = trimmed.trim_end();
            }
            Some(Heading {
                level: level as u8,
                text: text.to_owned(),
                offset,
            })
        })
        .collect()
}

/// The task list items of `text`: list items, at any depth, that begin with
/// `[ ]`, `[x]`, or `[X]`.
pub fn tasks(text: &str) -> Vec<Task> {
    prose_lines(text)
        .filter_map(|(line, offset, number)| {
            let rest = line.trim_start_matches([' ', '\t']);
            // A bullet, or a number and `.` or `)`.
            let after = if let Some(after) = rest
                .strip_prefix("- ")
                .or_else(|| rest.strip_prefix("* "))
                .or_else(|| rest.strip_prefix("+ "))
            {
                after
            } else {
                let digits = rest.chars().take_while(char::is_ascii_digit).count();
                if digits == 0 || digits > 9 {
                    return None;
                }
                rest[digits..]
                    .strip_prefix(". ")
                    .or_else(|| rest[digits..].strip_prefix(") "))?
            };
            let after = after.trim_start_matches(' ');
            let done = match after.get(..3)? {
                "[ ]" => false,
                "[x]" | "[X]" => true,
                _ => return None,
            };
            let text = &after[3..];
            if !text.is_empty() && !text.starts_with([' ', '\t']) {
                return None;
            }
            Some(Task {
                text: text.trim().to_owned(),
                done,
                offset,
                line: number,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Heading, Task, headings, tasks};

    const TEXT: &str = "---\ntitle: x\n# not a heading\n---\n# Plan ##\n\nSome text #tag\n\n```\n# code\n- [ ] code\n```\n## Next steps\n- [ ] write\n  - [x] nested done\n3. [X] numbered\n- [link](x)\n####### seven\n#nospace\n";

    #[test]
    fn headings_are_read_outside_code_and_front_matter() {
        let offset = |needle: &str| TEXT.find(needle).unwrap();
        assert_eq!(
            headings(TEXT),
            vec![
                Heading {
                    level: 1,
                    text: "Plan".into(),
                    offset: offset("# Plan"),
                },
                Heading {
                    level: 2,
                    text: "Next steps".into(),
                    offset: offset("## Next"),
                },
            ]
        );
    }

    #[test]
    fn tasks_are_list_items_with_a_checkbox() {
        let found = tasks(TEXT);
        assert_eq!(
            found,
            vec![
                Task {
                    text: "write".into(),
                    done: false,
                    offset: TEXT.find("- [ ] write").unwrap(),
                    line: 13,
                },
                Task {
                    text: "nested done".into(),
                    done: true,
                    offset: TEXT.find("  - [x]").unwrap(),
                    line: 14,
                },
                Task {
                    text: "numbered".into(),
                    done: true,
                    offset: TEXT.find("3. [X]").unwrap(),
                    line: 15,
                },
            ]
        );
    }
}
